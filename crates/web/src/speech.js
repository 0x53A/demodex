// Spoken-reply playback glue: one reused audio element so a single user
// gesture (enabling the checkbox, pressing Play) unlocks later playback on
// browsers with strict autoplay policies. Clips play sequentially. Widgets
// subscribe to the shared player state and render only their own clip.
let player = null;
let playing = false;
let current = null; // clip ID loaded into the element (null for unlock/idle)
const queue = [];
const listeners = new Map();
let nextListener = 1;
const SILENT = "data:audio/wav;base64,UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAIA+AAACABAAZGF0YQAAAAA=";

function emit() {
  const audio = player;
  const clip = current || "";
  const active = !!(audio && current);
  const time = active ? audio.currentTime || 0 : 0;
  const duration = active && Number.isFinite(audio.duration) ? audio.duration : 0;
  const isPlaying = active && !audio.paused && !audio.ended;
  for (const callback of listeners.values()) {
    try { callback(clip, isPlaying, time, duration); } catch (_) {}
  }
}

function element() {
  if (!player) {
    player = new Audio();
    player.preload = "auto";
    player.addEventListener("ended", () => { emit(); next(); });
    player.addEventListener("error", () => { if (playing) next(); });
    for (const event of ["play", "pause", "timeupdate", "loadedmetadata", "durationchange", "seeked"]) {
      player.addEventListener(event, emit);
    }
  }
  return player;
}

function next() {
  playing = false;
  const entry = queue.shift();
  if (!entry) return;
  const audio = element();
  playing = true;
  current = entry.clip || null;
  audio.src = entry.url;
  emit();
  audio.play().then(entry.resolve, (error) => { entry.reject(String(error && error.name || error)); next(); });
}

export function unlockAudio() {
  const audio = element();
  if (playing || current) return;
  audio.src = SILENT;
  audio.play().catch(() => {});
}

// Resolves once the clip starts playing; rejects if the browser refuses.
// `interrupt` (manual Play) stops the current clip and clears the queue.
export function playClip(url, interrupt, clip) {
  return new Promise((resolve, reject) => {
    if (interrupt) {
      for (const entry of queue.splice(0)) entry.reject("Superseded");
      element().pause();
      playing = false;
    }
    queue.push({ url, resolve, reject, clip });
    if (!playing) next();
  });
}

// Pause or resume `clip` if it is the loaded clip; replays it from the start
// after it ended. Returns false when the clip is not loaded (caller fetches).
export function toggleClip(clip) {
  if (!player || current !== clip) return false;
  if (!player.paused && !player.ended) {
    playing = false; // a paused clip must not hold back queued auto-play
    player.pause();
  } else {
    if (player.ended) player.currentTime = 0;
    playing = true;
    player.play().catch(() => { playing = false; emit(); });
  }
  return true;
}

export function seekClip(clip, seconds) {
  if (!player || current !== clip || !Number.isFinite(seconds)) return;
  player.currentTime = Math.max(0, seconds);
}

export function stopClips() {
  for (const entry of queue.splice(0)) entry.reject("Stopped");
  if (player) player.pause();
  playing = false;
  emit();
}

export function onPlayerState(callback) {
  const id = nextListener++;
  listeners.set(id, callback);
  emit();
  return id;
}

export function offPlayerState(id) {
  listeners.delete(id);
}

export function pageVisible() {
  return document.visibilityState === "visible";
}
