//! Windows Spotify process-loopback capture and its bounded PCM reader.

use std::io::{self, Read};

#[cfg(windows)]
mod windows_capture {
    use super::*;
    use std::collections::VecDeque;
    use std::mem::size_of;
    use std::panic::AssertUnwindSafe;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc, Condvar, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use tokio::sync::mpsc as tokio_mpsc;
    use wasapi::{AudioClient, Direction, SampleType, StreamMode, WaveFormat};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_EVENT, WAIT_OBJECT_0};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, OpenProcess, SetEvent, WaitForMultipleObjects, PROCESS_SYNCHRONIZE,
    };

    // Keep at most 250 ms so a slow reader cannot grow memory or add large latency.
    const RING_CAPACITY_SAMPLES: usize = 48_000 * 2 / 4;
    const SILENCE_WAIT: Duration = Duration::from_millis(20);

    #[derive(Debug, Clone)]
    pub enum CaptureEvent {
        Ended(String),
    }

    struct PcmRing {
        samples: Mutex<VecDeque<f32>>,
        ready: Condvar,
        dropped: Mutex<u64>,
    }

    impl PcmRing {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                samples: Mutex::new(VecDeque::with_capacity(RING_CAPACITY_SAMPLES)),
                ready: Condvar::new(),
                dropped: Mutex::new(0),
            })
        }

        fn push(&self, samples: &[f32]) {
            if let Ok(mut ring) = self.samples.lock() {
                let overflow = ring
                    .len()
                    .saturating_add(samples.len())
                    .saturating_sub(RING_CAPACITY_SAMPLES);
                let drop_count = overflow.min(ring.len());
                for _ in 0..drop_count {
                    ring.pop_front();
                }
                let skip = overflow.saturating_sub(drop_count);
                if skip > 0 {
                    if let Ok(mut count) = self.dropped.lock() {
                        *count += skip as u64;
                    }
                }
                ring.extend(samples.iter().skip(skip).copied());
                if overflow > 0 {
                    if let Ok(mut count) = self.dropped.lock() {
                        *count += drop_count as u64;
                        if *count % (48_000 * 2) < samples.len() as u64 {
                            tracing::warn!("Spotify capture PCM ring overflow; dropped {} samples total", *count);
                        }
                    }
                }
                self.ready.notify_one();
            }
        }

        fn read_samples(&self, output: &mut [f32]) -> usize {
            let Ok(mut ring) = self.samples.lock() else {
                output.fill(0.0);
                return output.len();
            };
            if ring.len() < output.len() {
                let Ok((guard, _)) = self
                    .ready
                    .wait_timeout_while(ring, SILENCE_WAIT, |samples| samples.len() < output.len())
                else {
                    output.fill(0.0);
                    return output.len();
                };
                ring = guard;
            }
            let count = output.len().min(ring.len());
            for sample in output.iter_mut().take(count) {
                *sample = ring.pop_front().unwrap_or_default();
            }
            output[count..].fill(0.0);
            output.len()
        }
    }

    pub struct CaptureReader {
        ring: Arc<PcmRing>,
        muted: Arc<AtomicBool>,
    }

    impl Read for CaptureReader {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            let sample_count = output.len() / size_of::<f32>();
            if sample_count == 0 {
                return Ok(0);
            }
            let mut samples = vec![0.0f32; sample_count];
            self.ring.read_samples(&mut samples);
            if self.muted.load(Ordering::Relaxed) {
                samples.fill(0.0);
            }
            for (chunk, sample) in output.chunks_exact_mut(4).zip(samples) {
                chunk.copy_from_slice(&sample.to_le_bytes());
            }
            Ok(sample_count * size_of::<f32>())
        }
    }

    pub struct CaptureSession {
        stop_event: Option<usize>,
        muted: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl CaptureSession {
        pub fn start(events: tokio_mpsc::UnboundedSender<CaptureEvent>) -> Result<(Self, CaptureReader), String> {
            let process_id = find_spotify_process().ok_or_else(|| "Spotify.exe is not running".to_string())?;
            let stop_event = unsafe { CreateEventW(None, false, false, None) }
                .map_err(|error| format!("could not create capture stop event: {error}"))?;
            let ring = PcmRing::new();
            let muted = Arc::new(AtomicBool::new(false));
            let thread_started = Arc::new(AtomicBool::new(false));
            let (started_tx, started_rx) = mpsc::sync_channel(1);
            let thread_ring = Arc::clone(&ring);
            let thread_events = events.clone();
            let thread_stop_event = stop_event.0 as usize;
            let worker_started = Arc::clone(&thread_started);
            let started_fallback = started_tx.clone();
            let thread = thread::Builder::new()
                .name("spotify-wasapi-capture".into())
                .spawn(move || {
                    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        capture_worker(
                            process_id,
                            HANDLE(thread_stop_event as *mut _),
                            thread_ring,
                            started_tx,
                            worker_started,
                        )
                    }));
                    match result {
                        Ok(Ok(())) => {}
                        Ok(Err(message)) => {
                            if thread_started.load(Ordering::Acquire) {
                                let _ = thread_events.send(CaptureEvent::Ended(message));
                            }
                        }
                        Err(payload) => {
                            let message = panic_message(payload.as_ref());
                            tracing::error!("Spotify capture thread panicked: {message}");
                            if thread_started.load(Ordering::Acquire) {
                                let _ = thread_events.send(CaptureEvent::Ended(message));
                            } else {
                                let _ = started_fallback.try_send(Err(message));
                            }
                        }
                    }
                })
                .map_err(|error| {
                    unsafe {
                        let _ = CloseHandle(stop_event);
                    }
                    format!("could not start Spotify capture thread: {error}")
                })?;

            match started_rx.recv_timeout(Duration::from_secs(8)) {
                Ok(Ok(())) => {
                    tracing::info!("Spotify process-loopback capture started for PID {process_id}");
                    Ok((
                        Self {
                            stop_event: Some(stop_event.0 as usize),
                            muted: Arc::clone(&muted),
                            thread: Some(thread),
                        },
                        CaptureReader { ring, muted },
                    ))
                }
                Ok(Err(message)) => {
                    let _ = thread.join();
                    unsafe {
                        let _ = CloseHandle(stop_event);
                    }
                    Err(message)
                }
                Err(error) => {
                    unsafe {
                        let _ = SetEvent(HANDLE(stop_event.0));
                    }
                    let _ = thread.join();
                    unsafe {
                        let _ = CloseHandle(stop_event);
                    }
                    Err(format!("Spotify capture did not initialise: {error}"))
                }
            }
        }

        pub fn set_muted(&self, muted: bool) {
            self.muted.store(muted, Ordering::Relaxed);
        }

        pub fn stop(&mut self) {
            if let Some(stop_event) = self.stop_event.take() {
                unsafe {
                    let _ = SetEvent(HANDLE(stop_event as *mut _));
                }
                if let Some(thread) = self.thread.take() {
                    if thread.join().is_err() {
                        tracing::error!("Spotify capture thread panicked during shutdown");
                    }
                }
                unsafe {
                    let _ = CloseHandle(HANDLE(stop_event as *mut _));
                }
            }
            tracing::info!("Spotify process-loopback capture stopped");
        }
    }

    impl Drop for CaptureSession {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn capture_worker(
        process_id: u32,
        stop_event: HANDLE,
        ring: Arc<PcmRing>,
        started: mpsc::SyncSender<Result<(), String>>,
        thread_started: Arc<AtomicBool>,
    ) -> Result<(), String> {
        // COM must be initialised on the dedicated MTA capture thread, not the async runtime thread.
        let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if let Err(error) = init.ok() {
            let message = format!("COM initialisation failed: {error}");
            let _ = started.try_send(Err(message.clone()));
            return Err(message);
        }
        tracing::debug!("COM MTA initialized on Spotify capture thread");
        let _apartment = ComApartment;
        let started_fallback = started.clone();
        let outcome = capture_worker_com(process_id, stop_event, ring, started, &thread_started);
        if let Err(message) = &outcome {
            let _ = started_fallback.try_send(Err(message.clone()));
        }
        outcome
    }

    fn capture_worker_com(
        process_id: u32,
        stop_event: HANDLE,
        ring: Arc<PcmRing>,
        started: mpsc::SyncSender<Result<(), String>>,
        thread_started: &AtomicBool,
    ) -> Result<(), String> {
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, process_id) }
            .map_err(|error| format!("Spotify.exe exited or could not be monitored: {error}"))?;
        let process = OwnedHandle(process);
        tracing::debug!("Activating WASAPI process loopback for Spotify PID {process_id}");
        let mut client = AudioClient::new_application_loopback_client(process_id, true)
            .map_err(|error| format!("Windows process-loopback activation failed: {error}"))?;
        tracing::debug!("WASAPI process-loopback activation completed for PID {process_id}");
        let format = WaveFormat::new(32, 32, SampleType::Float, 48_000, 2, None);
        let block_align = format.get_blockalign();
        debug_assert_eq!(block_align, 2 * size_of::<f32>() as u32);
        debug_assert_eq!(format.get_avgbytespersec(), 48_000 * block_align);
        tracing::debug!("Initializing WASAPI capture using {format:?}");
        let mode = StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: 2_000_000,
        };
        client
            .initialize_client(&format, Direction::Capture, mode, None)
            .map_err(|error| format!("WASAPI could not initialise 48 kHz stereo capture: {error}"))?;
        tracing::debug!("WASAPI capture initialized for Spotify PID {process_id}");
        let audio_event = client
            .set_get_eventhandle()
            .map_err(|error| format!("could not create/set WASAPI event handle: {error}"))?;
        let capture = client
            .get_audiocaptureclient()
            .map_err(|error| format!("WASAPI capture client failed: {error}"))?;
        tracing::debug!("Starting WASAPI capture for Spotify PID {process_id}");
        client
            .start_stream()
            .map_err(|error| format!("WASAPI capture could not start: {error}"))?;
        thread_started.store(true, Ordering::Release);
        let mut stream = ActiveStream {
            client: &client,
            active: true,
        };
        tracing::debug!("WASAPI capture started for Spotify PID {process_id}");
        if started.send(Ok(())).is_err() {
            let _ = stream.stop();
            return Ok(());
        }

        let capture_result = (|| {
            let mut stop_error = None;
            loop {
                let wait =
                    unsafe { WaitForMultipleObjects(&[stop_event, audio_event.as_handle(), process.0], false, 250) };
                if wait == WAIT_OBJECT_0 {
                    break;
                }
                if wait.0 == WAIT_OBJECT_0.0 + 2 {
                    stop_error = Some("Spotify.exe closed during capture".to_string());
                    break;
                }
                if wait.0 == u32::MAX {
                    return Err("WASAPI wait for capture events failed".into());
                }
                if wait != WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                    continue;
                }

                loop {
                    let packet_frames = capture
                        .get_next_packet_size()
                        .map_err(|error| format!("WASAPI packet query failed: {error}"))?
                        .unwrap_or(0);
                    if packet_frames == 0 {
                        break;
                    }
                    let byte_len = (packet_frames as usize)
                        .checked_mul(block_align as usize)
                        .ok_or_else(|| "WASAPI packet size overflowed".to_string())?;
                    debug_assert_eq!(byte_len % block_align as usize, 0);
                    tracing::debug!("WASAPI GetBuffer requested: frames={packet_frames}, bytes={byte_len}");
                    let mut data = vec![0u8; byte_len];
                    let (frames, info) = capture
                        .read_from_device(&mut data)
                        .map_err(|error| format!("WASAPI could not read captured audio: {error}"))?;
                    let bytes_read = (frames as usize)
                        .checked_mul(block_align as usize)
                        .ok_or_else(|| "WASAPI returned packet size overflowed".to_string())?;
                    debug_assert!(bytes_read <= data.len());
                    debug_assert_eq!(data.len(), byte_len);
                    tracing::debug!(
                        "WASAPI GetBuffer completed: frames={frames}, flags={:?}, bytes={bytes_read}",
                        info.flags
                    );
                    if bytes_read > data.len() {
                        return Err("WASAPI returned more audio than the supplied buffer".into());
                    }
                    if frames != packet_frames {
                        return Err(format!(
                            "WASAPI packet frame count changed while reading ({packet_frames} -> {frames})"
                        ));
                    }
                    let samples = data[..bytes_read]
                        .chunks_exact(size_of::<f32>())
                        .map(|sample| f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]))
                        .collect::<Vec<_>>();
                    debug_assert_eq!(samples.len(), frames as usize * 2);
                    ring.push(&samples);
                }
            }
            if let Some(error) = stop_error {
                Err(error)
            } else {
                Ok(())
            }
        })();
        let stop_result = stream.stop();
        capture_result?;
        stop_result
    }

    struct ComApartment;

    impl Drop for ComApartment {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }

    struct ActiveStream<'a> {
        client: &'a AudioClient,
        active: bool,
    }

    impl ActiveStream<'_> {
        fn stop(&mut self) -> Result<(), String> {
            if !self.active {
                return Ok(());
            }
            self.active = false;
            self.client
                .stop_stream()
                .map_err(|error| format!("WASAPI capture could not stop: {error}"))
        }
    }

    impl Drop for ActiveStream<'_> {
        fn drop(&mut self) {
            if self.active {
                if let Err(error) = self.stop() {
                    tracing::error!("{error}");
                }
            }
        }
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
        if let Some(message) = payload.downcast_ref::<String>() {
            format!("Spotify capture thread panicked: {message}")
        } else if let Some(message) = payload.downcast_ref::<&str>() {
            format!("Spotify capture thread panicked: {message}")
        } else {
            "Spotify capture thread panicked".into()
        }
    }

    pub fn find_spotify_process() -> Option<u32> {
        let snapshot = OwnedHandle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?);
        let mut entry = PROCESSENTRY32W::default();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut processes = Vec::new();
        unsafe {
            if Process32FirstW(snapshot.0, &mut entry).is_ok() {
                loop {
                    let name = String::from_utf16_lossy(
                        &entry.szExeFile[..entry
                            .szExeFile
                            .iter()
                            .position(|c| *c == 0)
                            .unwrap_or(entry.szExeFile.len())],
                    );
                    if name.eq_ignore_ascii_case("Spotify.exe") {
                        processes.push((entry.th32ProcessID, entry.th32ParentProcessID));
                    }
                    if Process32NextW(snapshot.0, &mut entry).is_err() {
                        break;
                    }
                }
            }
        }
        let ids: std::collections::HashSet<u32> = processes.iter().map(|(id, _)| *id).collect();
        processes
            .iter()
            .find(|(_, parent)| !ids.contains(parent))
            .map(|(id, _)| *id)
            .or_else(|| processes.first().map(|(id, _)| *id))
    }

    pub use self::CaptureEvent as PublicCaptureEvent;
    pub use self::CaptureReader as PublicCaptureReader;
    pub use self::CaptureSession as PublicCaptureSession;
}

#[cfg(windows)]
pub use windows_capture::{
    find_spotify_process, PublicCaptureEvent as CaptureEvent, PublicCaptureReader as CaptureReader,
    PublicCaptureSession as CaptureSession,
};

#[cfg(not(windows))]
#[derive(Debug, Clone)]
pub enum CaptureEvent {
    Ended(String),
}

#[cfg(not(windows))]
pub struct CaptureReader;

#[cfg(not(windows))]
impl Read for CaptureReader {
    fn read(&mut self, _output: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Spotify capture is only supported on Windows",
        ))
    }
}

#[cfg(not(windows))]
pub struct CaptureSession;

#[cfg(not(windows))]
impl CaptureSession {
    pub fn start(_events: tokio::sync::mpsc::UnboundedSender<CaptureEvent>) -> Result<(Self, CaptureReader), String> {
        Err("Spotify process-loopback capture is only supported on Windows".into())
    }

    pub fn set_muted(&self, _muted: bool) {}

    pub fn stop(&mut self) {}
}

#[cfg(not(windows))]
pub fn find_spotify_process() -> Option<u32> {
    None
}
