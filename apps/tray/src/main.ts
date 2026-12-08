// Popup front-end: list speakers, connect/disconnect, drive the volume slider.
// Everything protocol-related happens in the Rust side; this file only calls
// the five commands exposed by src-tauri/src/main.rs.

import { invoke } from "@tauri-apps/api/core";

type Speaker = {
  name: string;
  host: string;
  model: string | null;
  homepod: boolean;
  stereo_pair: boolean;
};

type Status = {
  state: string;
  selected: string | null;
  volume_pct: number;
  error: string | null;
};

const speakersEl = document.querySelector<HTMLElement>("#speakers")!;
const toggleEl = document.querySelector<HTMLButtonElement>("#toggle")!;
const refreshEl = document.querySelector<HTMLButtonElement>("#refresh")!;
const volumeEl = document.querySelector<HTMLInputElement>("#volume")!;
const volumeValueEl = document.querySelector<HTMLOutputElement>("#volume-value")!;
const stateEl = document.querySelector<HTMLElement>("#state")!;
const errorEl = document.querySelector<HTMLElement>("#error")!;

let speakers: Speaker[] = [];
let status: Status = { state: "Idle", selected: null, volume_pct: 70, error: null };
let selectedName: string | null = null;

function renderSpeakers() {
  if (speakers.length === 0) {
    speakersEl.innerHTML = '<p class="empty">no speakers found — is the HomePod awake?</p>';
    toggleEl.disabled = true;
    return;
  }

  speakersEl.replaceChildren(
    ...speakers.map((speaker) => {
      const row = document.createElement("div");
      row.className = "speaker" + (speaker.name === selectedName ? " selected" : "");
      row.addEventListener("click", () => {
        selectedName = speaker.name;
        renderSpeakers();
        updateToggle();
      });

      const name = document.createElement("span");
      name.className = "name";
      name.textContent = speaker.name;

      const meta = document.createElement("span");
      meta.className = "meta";
      const tags: string[] = [];
      if (speaker.homepod) tags.push("HomePod");
      if (speaker.stereo_pair) tags.push("pair");
      meta.textContent = tags.join(" · ");

      row.append(name, meta);
      return row;
    }),
  );
  updateToggle();
}

function updateToggle() {
  const streaming = status.state === "Streaming";
  const connecting = status.state === "Connecting";
  toggleEl.disabled = connecting || (!streaming && !selectedName);
  toggleEl.textContent = streaming ? "Disconnect" : connecting ? "Connecting…" : "Connect";
}

function renderStatus() {
  stateEl.textContent =
    status.state === "Streaming" && status.selected
      ? `streaming to ${status.selected}`
      : status.state;
  errorEl.textContent = status.error ?? "";
  volumeEl.value = String(Math.round(status.volume_pct));
  volumeValueEl.textContent = `${Math.round(status.volume_pct)}%`;
  updateToggle();
}

async function refreshSpeakers() {
  speakersEl.innerHTML = '<p class="empty">looking for speakers…</p>';
  try {
    speakers = await invoke<Speaker[]>("speakers");
    if (!selectedName && speakers.length > 0) selectedName = speakers[0].name;
    renderSpeakers();
  } catch (error) {
    speakersEl.innerHTML = `<p class="empty">discovery failed: ${String(error)}</p>`;
  }
}

async function pollStatus() {
  try {
    status = await invoke<Status>("status");
    renderStatus();
  } catch {
    /* transient while a session is being torn down */
  }
}

toggleEl.addEventListener("click", async () => {
  try {
    if (status.state === "Streaming") {
      status = await invoke<Status>("disconnect");
    } else if (selectedName) {
      toggleEl.disabled = true;
      toggleEl.textContent = "Connecting…";
      status = await invoke<Status>("connect", { name: selectedName });
    }
  } catch (error) {
    errorEl.textContent = String(error);
    await pollStatus();
  }
  renderStatus();
});

refreshEl.addEventListener("click", () => void refreshSpeakers());

volumeEl.addEventListener("input", () => {
  volumeValueEl.textContent = `${volumeEl.value}%`;
});

volumeEl.addEventListener("change", async () => {
  try {
    status = await invoke<Status>("set_volume", { pct: Number(volumeEl.value) });
    renderStatus();
  } catch (error) {
    errorEl.textContent = String(error);
  }
});

void refreshSpeakers();
void pollStatus();
setInterval(() => void pollStatus(), 1000);
