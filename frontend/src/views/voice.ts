import type { AppConfig, GuildView, VoiceChannelView, VoiceStatus } from "../api";
import { api } from "../api";
import { byId, errorText, setMessage } from "../ui";

let guilds: GuildView[] = [];
let channels: VoiceChannelView[] = [];
let voiceStatus: VoiceStatus = {
  guild_id: null,
  guild_name: null,
  channel_id: null,
  channel_name: null,
  connected: false,
};
let selectedGuild = "";
let loading = false;

export async function refreshVoicePicker(config: AppConfig | null): Promise<void> {
  if (loading) return;
  loading = true;
  try {
    guilds = await api.listGuilds();
    const guildSelect = byId<HTMLSelectElement>("voice-guild");
    const previous = guildSelect.value || selectedGuild;
    selectedGuild =
      guilds.find((guild) => guild.id === previous)?.id ??
      guilds.find((guild) => guild.id === config?.last_guild_id)?.id ??
      guilds[0]?.id ??
      "";
    guildSelect.replaceChildren(
      ...guilds.map((guild) => {
        const option = document.createElement("option");
        option.value = guild.id;
        option.textContent = guild.name;
        return option;
      }),
    );
    guildSelect.value = selectedGuild;
    if (selectedGuild) {
      channels = await api.listVoiceChannels(selectedGuild);
    } else {
      channels = [];
    }
    renderChannels();
    voiceStatus = await api.getVoiceStatus();
    renderStatus();
  } catch (error) {
    setMessage("voice-message", errorText(error), 8000);
  } finally {
    loading = false;
  }
}

function renderChannels(): void {
  const select = byId<HTMLSelectElement>("voice-channel");
  const previous = select.value;
  const groups = new Map<string, VoiceChannelView[]>();
  for (const channel of channels) {
    const category = channel.category_name ?? "No category";
    const list = groups.get(category) ?? [];
    list.push(channel);
    groups.set(category, list);
  }
  select.replaceChildren();
  for (const [category, items] of groups) {
    const group = document.createElement("optgroup");
    group.label = category;
    for (const channel of items) {
      const option = document.createElement("option");
      option.value = channel.id;
      const kind = channel.channel_type === "stage" ? "Stage" : "Voice";
      const names = channel.members.slice(0, 3).join(", ");
      const remainder = channel.members.length > 3 ? ` +${channel.members.length - 3}` : "";
      const members = names ? ` · ${names}${remainder}` : "";
      option.textContent = `${kind}: ${channel.name} (${channel.member_count})${members}`;
      group.append(option);
    }
    select.append(group);
  }
  if (channels.some((channel) => channel.id === previous)) select.value = previous;
  byId<HTMLButtonElement>("voice-join").disabled = !selectedGuild || !select.value;
  if (channels.length === 0) setMessage("voice-message", "No voice or stage channels were found.", 0);
}

function renderStatus(): void {
  const connected = voiceStatus.connected && voiceStatus.channel_name;
  byId("voice-status").textContent = connected
    ? `Connected to ${voiceStatus.channel_name} · ${voiceStatus.guild_name ?? "Discord server"}`
    : "Not connected";
  byId<HTMLButtonElement>("voice-leave").disabled = !voiceStatus.connected;
  const selectedChannel = byId<HTMLSelectElement>("voice-channel").value;
  byId<HTMLButtonElement>("voice-join").textContent =
    voiceStatus.connected && (voiceStatus.guild_id !== selectedGuild || voiceStatus.channel_id !== selectedChannel)
      ? "Move"
      : "Join";
}

export function bindVoicePicker(config: () => AppConfig | null, onUpdated: () => void): void {
  byId("voice-guild").addEventListener("change", async (event) => {
    selectedGuild = (event.currentTarget as HTMLSelectElement).value;
    if (selectedGuild) {
      try {
        await api.rememberGuild(selectedGuild);
        channels = await api.listVoiceChannels(selectedGuild);
        renderChannels();
      } catch (error) {
        setMessage("voice-message", errorText(error), 8000);
      }
    }
    renderStatus();
  });
  byId("voice-channel").addEventListener("change", renderStatus);
  byId("voice-join").addEventListener("click", async () => {
    const channelId = byId<HTMLSelectElement>("voice-channel").value;
    if (!selectedGuild || !channelId) return;
    const button = byId<HTMLButtonElement>("voice-join");
    button.disabled = true;
    setMessage("voice-message", "Connecting…", 0);
    try {
      await api.joinVoiceChannel(selectedGuild, channelId);
      setMessage("voice-message", "Voice connection established.", 5000);
      await refreshVoicePicker(config());
      onUpdated();
    } catch (error) {
      setMessage("voice-message", errorText(error), 10000);
      await refreshVoicePicker(config());
    } finally {
      button.disabled = false;
    }
  });
  byId("voice-leave").addEventListener("click", async () => {
    try {
      await api.leaveVoiceChannel();
      setMessage("voice-message", "Left the voice channel.", 5000);
      await refreshVoicePicker(config());
      onUpdated();
    } catch (error) {
      setMessage("voice-message", errorText(error), 10000);
    }
  });
  byId("voice-join-mine").addEventListener("click", async () => {
    try {
      await api.joinMyChannel();
      setMessage("voice-message", "Joined your current voice channel.", 5000);
      await refreshVoicePicker(config());
      onUpdated();
    } catch (error) {
      setMessage("voice-message", errorText(error), 10000);
    }
  });
}

export function focusVoicePicker(): void {
  byId("voice-guild").focus();
  byId("voice-panel").scrollIntoView({ behavior: "smooth", block: "center" });
}
