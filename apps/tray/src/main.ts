// Tray popup logic — SKELETON.
//
// The function names below are the engine contract from docs/DESIGN.md.
// They will be Tauri commands backed by the Rust `engine` crate, e.g.:
//
//   import { invoke } from "@tauri-apps/api/core";
//   const receivers = await invoke("list_receivers");
//
// Until src-tauri is wired to the engine, this file only drives the
// static layout so the popup can be opened and eyeballed.

const speakersEl = document.querySelector<HTMLUListElement>("#speakers")!;
const connectBtn = document.querySelector<HTMLButtonElement>("#connect")!;
const volumeEl = document.querySelector<HTMLInputElement>("#volume")!;
const volumeValue = document.querySelector<HTMLSpanElement>("#volume-value")!;

interface Speaker {
  name: string;
  model: string | null;
  selected: boolean;
}

function renderSpeakers(speakers: Speaker[]) {
  speakersEl.replaceChildren();
  if (speakers.length === 0) {
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = "No AirPlay speakers found";
    speakersEl.append(li);
    return;
  }
  for (const s of speakers) {
    const li = document.createElement("li");
    li.textContent = s.name;
    li.classList.toggle("selected", s.selected);
    li.addEventListener("click", () => {
      // TODO(engine): invoke("select_speaker", { name: s.name })
      console.log("select speaker:", s.name);
    });
    speakersEl.append(li);
  }
}

connectBtn.addEventListener("click", () => {
  // TODO(engine): invoke(connectBtn.dataset.state === "streaming"
  //   ? "disconnect" : "connect")
  console.log("connect/disconnect pressed");
});

volumeEl.addEventListener("input", () => {
  volumeValue.textContent = `${volumeEl.value}%`;
  // TODO(engine): invoke("set_volume", { slider: Number(volumeEl.value) / 100 })
});

// TODO(engine): on popup show -> invoke("start_discovery") and subscribe
// to engine state events to re-render the list / state dot.
renderSpeakers([]);
