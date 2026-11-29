const button = document.querySelector("#play");
const pauseButton = document.querySelector("#pause");
const stopButton = document.querySelector("#stop");
const jitter = document.querySelector("#jitter");
const monitorMode = document.querySelector("#monitor-mode");
const streamTitle = document.querySelector("#stream-title");
const trackName = document.querySelector("#track-name");
const dawName = document.querySelector("#daw-name");
const projectName = document.querySelector("#project-name");
const status = document.querySelector("#status");
const codec = document.querySelector("#codec");
const opusBitrate = document.querySelector("#opus-bitrate");
const opusBitrateLabel = document.querySelector("#opus-bitrate-label");
const opusPlayer = document.querySelector("#opus-player");
const installButton = document.querySelector("#install-app");
const installNote = document.querySelector("#install-note");
const eqLow = document.querySelector("#eq-low");
const eqMid = document.querySelector("#eq-mid");
const eqMidFrequency = document.querySelector("#eq-mid-frequency");
const eqHigh = document.querySelector("#eq-high");
const eqToggle = document.querySelector("#eq-toggle");
const eqReset = document.querySelector("#eq-reset");
const recordButton = document.querySelector("#record");
const recordDownload = document.querySelector("#record-download");
const recordStatus = document.querySelector("#record-status");

let audioContext;
let socket;
let worklet;
let legacyNode;
let legacyBuffer;
let lowFilter;
let midFilter;
let highFilter;
let sourceRate = 48000;
let initialized = false;
let playing = false;
let intentionalClose = false;
let compatibilityMode = false;
let selectedCodec = "pcm";
let metadataTimer;
let browserUnderruns = 0;
let lastServerJitterRevision = 0;
let eqEnabled = true;
let recording = false;
let recordingChunks = [];
let recordingSamples = 0;
let recordingStartedAt = 0;
let recordingUrl;
const MAX_RECORDING_SECONDS = 300;
const analyzer = new StreamAnalyzer();

function setStatus(message) {
  status.textContent = message;
}

function setControls(mode) {
  if (mode === "connecting") {
    button.disabled = true;
    pauseButton.disabled = true;
    stopButton.disabled = true;
  } else if (mode === "playing") {
    button.disabled = true;
    pauseButton.disabled = false;
    stopButton.disabled = false;
    recordButton.disabled = selectedCodec !== "pcm";
  } else if (mode === "paused") {
    button.disabled = false;
    button.textContent = "Resume playback";
    pauseButton.disabled = true;
    stopButton.disabled = false;
    recordButton.disabled = selectedCodec !== "pcm";
  } else {
    button.disabled = false;
    button.textContent = "Start playback";
    pauseButton.disabled = true;
    stopButton.disabled = true;
    recordButton.disabled = true;
  }
}

function updateMetadata(info) {
  streamTitle.textContent = info.streamTitle || "Studio Audio Caster";
  trackName.textContent = info.trackName || "VST3 host audio";
  dawName.textContent = info.daw || "VST3 host";
  projectName.textContent = info.project || "Untitled project";
  if ("mediaSession" in navigator && "MediaMetadata" in window) {
    navigator.mediaSession.metadata = new MediaMetadata({
      title: info.project || info.streamTitle || "Studio Audio Caster",
      artist: info.trackName || "VST3 host audio",
      album: info.daw || "VST3 host",
    });
  }
}

function resetPlayer() {
  worklet?.port.postMessage({ reset: true });
  if (legacyBuffer) {
    legacyBuffer.read = 0;
    legacyBuffer.write = 0;
    legacyBuffer.available = 0;
    legacyBuffer.position = 0;
    legacyBuffer.ready = false;
  }
}

function receivePacket(packet) {
  if (!playing) return;
  const samples = new Float32Array(packet, 20);
  analyzer.update(samples);
  if (recording) {
    if (recordingSamples / 2 / sourceRate >= MAX_RECORDING_SECONDS) {
      finishRecording();
    } else {
      recordingChunks.push(new Float32Array(samples));
      recordingSamples += samples.length;
    }
  }
  if (worklet) {
    const audio = packet.slice(20);
    worklet.port.postMessage(audio, [audio]);
  } else if (legacyBuffer) {
    legacyBuffer.append(new Float32Array(packet, 20));
  }
}

function monitorStereo(left, right) {
  const mid = (left + right) * 0.5;
  const side = (left - right) * 0.5;
  switch (monitorMode.value) {
    case "mid": return [mid, mid];
    case "side": return [side, -side];
    case "mono": return [mid, mid];
    case "left": return [left, left];
    case "right": return [right, right];
    default: return [left, right];
  }
}

function createLegacyPlayer(jitterMs) {
  const node = audioContext.createScriptProcessor(512, 0, 2);
  const capacity = Math.max(16384, Math.round(sourceRate * 0.12));
  legacyBuffer = {
    left: new Float32Array(capacity),
    right: new Float32Array(capacity),
    capacity,
    read: 0,
    write: 0,
    available: 0,
    position: 0,
    ready: false,
    target: Math.round(sourceRate * jitterMs / 1000),
    ratio: sourceRate / audioContext.sampleRate,
    append(input) {
      for (let index = 0; index + 1 < input.length; index += 2) {
        this.left[this.write] = input[index];
        this.right[this.write] = input[index + 1];
        this.write = (this.write + 1) % this.capacity;
        if (this.available === this.capacity) this.read = (this.read + 1) % this.capacity;
        else this.available++;
      }
    }
  };
  node.onaudioprocess = ({ outputBuffer }) => {
    const left = outputBuffer.getChannelData(0);
    const right = outputBuffer.getChannelData(1);
    const buffer = legacyBuffer;
    if (!buffer.ready && buffer.available >= buffer.target) buffer.ready = true;
    for (let frame = 0; frame < left.length; frame++) {
      if (!buffer.ready || buffer.available < 2) {
        left[frame] = 0;
        right[frame] = 0;
        if (buffer.ready) browserUnderruns++;
        buffer.ready = false;
        continue;
      }
      const base = Math.floor(buffer.position);
      const fraction = buffer.position - base;
      const indexA = (buffer.read + base) % buffer.capacity;
      const indexB = (indexA + 1) % buffer.capacity;
      const sourceLeft = buffer.left[indexA] * (1 - fraction) + buffer.left[indexB] * fraction;
      const sourceRight = buffer.right[indexA] * (1 - fraction) + buffer.right[indexB] * fraction;
      [left[frame], right[frame]] = monitorStereo(sourceLeft, sourceRight);
      buffer.position += buffer.ratio;
      if (buffer.position >= 1) {
        const consumed = Math.floor(buffer.position);
        buffer.position -= consumed;
        buffer.read = (buffer.read + consumed) % buffer.capacity;
        buffer.available -= consumed;
      }
    }
  };
  legacyNode = node;
  return node;
}

function updateEqLabels() {
  document.querySelector("#eq-low-value").textContent = `${Number(eqLow.value).toFixed(1)} dB`;
  document.querySelector("#eq-mid-value").textContent = `${Number(eqMid.value).toFixed(1)} dB`;
  document.querySelector("#eq-mid-frequency-value").textContent = `${eqMidFrequency.value} Hz`;
  document.querySelector("#eq-high-value").textContent = `${Number(eqHigh.value).toFixed(1)} dB`;
  if (lowFilter) {
    lowFilter.gain.value = eqEnabled ? Number(eqLow.value) : 0;
    midFilter.gain.value = eqEnabled ? Number(eqMid.value) : 0;
    midFilter.frequency.value = Number(eqMidFrequency.value);
    highFilter.gain.value = eqEnabled ? Number(eqHigh.value) : 0;
  }
}

function formatDuration(seconds) {
  const minutes = Math.floor(seconds / 60);
  return `${minutes}:${Math.floor(seconds % 60).toString().padStart(2, "0")}`;
}

function buildWav(chunks) {
  const sampleCount = chunks.reduce((sum, chunk) => sum + chunk.length, 0);
  const dataSize = sampleCount * 4;
  const header = new ArrayBuffer(44);
  const view = new DataView(header);
  const write = (offset, text) => [...text].forEach((character, index) => {
    view.setUint8(offset + index, character.charCodeAt(0));
  });
  write(0, "RIFF");
  view.setUint32(4, 36 + dataSize, true);
  write(8, "WAVE");
  write(12, "fmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 3, true);
  view.setUint16(22, 2, true);
  view.setUint32(24, sourceRate, true);
  view.setUint32(28, sourceRate * 8, true);
  view.setUint16(32, 8, true);
  view.setUint16(34, 32, true);
  write(36, "data");
  view.setUint32(40, dataSize, true);
  return new Blob([header, ...chunks], { type: "audio/wav" });
}

function updateRecordingStatus() {
  const seconds = recording
    ? (performance.now() - recordingStartedAt) / 1000
    : recordingSamples / 2 / sourceRate;
  recordStatus.textContent = `${recording ? "Recording" : "Not recording"} · ${formatDuration(seconds)}`;
  document.querySelector("#meter-recording").textContent = recording ? "On" : "Off";
}

function startRecording() {
  if (recording) return;
  recordingChunks = [];
  recordingSamples = 0;
  recordingStartedAt = performance.now();
  recording = true;
  recordButton.textContent = "Stop recording";
  recordDownload.disabled = true;
  if (recordingUrl) {
    URL.revokeObjectURL(recordingUrl);
    recordingUrl = undefined;
  }
  updateRecordingStatus();
}

function finishRecording() {
  if (!recording) return;
  recording = false;
  recordButton.textContent = "Start recording";
  recordingUrl = URL.createObjectURL(buildWav(recordingChunks));
  recordDownload.disabled = false;
  updateRecordingStatus();
}

function connectProcessingChain(sourceNode) {
  lowFilter = audioContext.createBiquadFilter();
  lowFilter.type = "lowshelf";
  lowFilter.frequency.value = 180;
  midFilter = audioContext.createBiquadFilter();
  midFilter.type = "peaking";
  midFilter.Q.value = 0.9;
  highFilter = audioContext.createBiquadFilter();
  highFilter.type = "highshelf";
  highFilter.frequency.value = 5000;
  updateEqLabels();
  sourceNode.connect(lowFilter);
  lowFilter.connect(midFilter);
  midFilter.connect(highFilter);
  highFilter.connect(audioContext.destination);
}

async function loadStreamInfo() {
  const response = await fetch("/info");
  if (!response.ok) throw new Error(`server returned ${response.status}`);
  const info = await response.json();
  updateMetadata(info);
  return info;
}

async function initializeAudio() {
  const info = await loadStreamInfo();
  sourceRate = info.sampleRate;
  const savedJitter = Number(localStorage.getItem("studioAudioCaster.jitterMs"));
  jitter.value = [30, 60, 120].includes(savedJitter)
    ? String(savedJitter)
    : String(info.jitterMs);
  lastServerJitterRevision = info.jitterRevision || 0;
  const AudioContextConstructor = window.AudioContext || window.webkitAudioContext;
  if (!AudioContextConstructor) throw new Error("Web Audio is not supported by this browser");
  try {
    audioContext = new AudioContextConstructor({ sampleRate: sourceRate, latencyHint: "interactive" });
  } catch {
    audioContext = new AudioContextConstructor({ latencyHint: "interactive" });
  }

  let sourceNode;
  if (window.isSecureContext && audioContext.audioWorklet) {
    try {
      await audioContext.audioWorklet.addModule("/audio-worklet.js");
      sourceNode = new AudioWorkletNode(audioContext, "studio-audio-player", {
        processorOptions: {
          sourceRate,
          jitterMs: Number(jitter.value),
          mode: monitorMode.value
        }
      });
      worklet = sourceNode;
            sourceNode.port.onmessage = ({ data }) => {
              if (data?.underrun) browserUnderruns++;
            };
    } catch {
      compatibilityMode = true;
      sourceNode = createLegacyPlayer(Number(jitter.value));
    }
  } else {
    compatibilityMode = true;
    sourceNode = createLegacyPlayer(Number(jitter.value));
  }
  connectProcessingChain(sourceNode);
  initialized = true;
}

function disconnectSocket() {
  intentionalClose = true;
  if (socket && socket.readyState < WebSocket.CLOSING) socket.close();
}

async function connectSocket() {
  socket = new WebSocket(`${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/ws`);
  socket.binaryType = "arraybuffer";
  intentionalClose = false;
  socket.addEventListener("open", async () => {
    await audioContext.resume();
    playing = true;
    setControls("playing");
    setStatus(compatibilityMode ? "Playing (compatibility mode)" : "Playing");
    document.querySelector("#stream-status").textContent =
      `Lossless PCM · ${sourceRate / 1000} kHz stereo · ${jitter.value} ms buffer · ${browserUnderruns} underruns`;
  });
  socket.addEventListener("message", ({ data }) => {
    if (typeof data === "string") {
      try {
        const message = JSON.parse(data);
        if (message.type === "metadata") {
          updateMetadata({
            daw: message.daw,
            project: message.project,
            streamTitle: streamTitle.textContent,
            trackName: trackName.textContent
          });
          if (
            typeof message.jitterRevision === "number" &&
            message.jitterRevision !== lastServerJitterRevision
          ) {
            lastServerJitterRevision = message.jitterRevision;
            jitter.value = String(message.jitterMs);
            localStorage.setItem("studioAudioCaster.jitterMs", jitter.value);
            setJitter(message.jitterMs);
          }
        }
      } catch {}
    } else {
      receivePacket(data);
    }
  });
  socket.addEventListener("close", () => {
    clearInterval(metadataTimer);
    if (!intentionalClose && playing) {
      playing = false;
      setControls("stopped");
      setStatus("Disconnected");
    }
  });
  socket.addEventListener("error", () => setStatus("Connection failed"));
}

async function start() {
  setControls("connecting");
  setStatus("Connecting...");
  const info = await loadStreamInfo();
  sourceRate = info.sampleRate;
  if (selectedCodec === "opus") {
    if (!opusPlayer.canPlayType('audio/ogg; codecs="opus"')) {
      throw new Error("This browser reports no Ogg Opus playback support. Select Lossless PCM.");
    }
    const opusUrl = new URL(
      `/stream.opus?bitrate=${encodeURIComponent(opusBitrate.value)}`,
      window.location.href
    );
    opusPlayer.removeAttribute("src");
    opusPlayer.src = opusUrl.href;
    opusPlayer.load();
    playing = true;
    setControls("playing");
    setStatus(`Connecting to Opus at ${Number(opusBitrate.value) / 1000} kbit/s...`);
    metadataTimer = setInterval(() => loadStreamInfo().catch(() => {}), 15000);
    const playbackStarted = new Promise((resolve, reject) => {
      const onPlaying = () => {
        cleanup();
        resolve();
      };
      const onError = () => {
        cleanup();
        reject(new Error(
          "The browser blocked or could not decode the Opus stream. Use Lossless PCM or provide an HTTPS origin."
        ));
      };
      const cleanup = () => {
        opusPlayer.removeEventListener("playing", onPlaying);
        opusPlayer.removeEventListener("error", onError);
      };
      opusPlayer.addEventListener("playing", onPlaying, { once: true });
      opusPlayer.addEventListener("error", onError, { once: true });
    });
    const playRequest = opusPlayer.play();
    Promise.race([
      playbackStarted,
      new Promise((_, reject) => setTimeout(
        () => reject(new Error("No Opus data arrived within 8 seconds. Check audio processing and try Lossless PCM.")),
        8000
      ))
    ]).then(() => {
      if (playing && selectedCodec === "opus") {
        setStatus(`Playing Opus at ${Number(opusBitrate.value) / 1000} kbit/s`);
      }
    }).catch(error => {
      if (playing && selectedCodec === "opus") {
        playing = false;
        opusPlayer.pause();
        setControls("stopped");
        setStatus(error.message);
      }
    });
    playRequest.catch(error => {
      if (playing && selectedCodec === "opus") {
        setStatus(`Opus start was blocked: ${error.message}`);
      }
    });
  } else {
    if (!initialized) await initializeAudio();
    else await loadStreamInfo();
    resetPlayer();
    await connectSocket();
    analyzer.reset();
  }
}

async function pause() {
  if (!playing) return;
  playing = false;
  if (selectedCodec === "opus") {
    opusPlayer.pause();
  } else {
    disconnectSocket();
    await audioContext.suspend();
  }
  setControls("paused");
  setStatus("Paused");
}

async function stop() {
  if (!initialized && selectedCodec !== "opus") return;
  playing = false;
  clearInterval(metadataTimer);
  if (selectedCodec === "opus") {
    opusPlayer.pause();
    opusPlayer.removeAttribute("src");
    opusPlayer.load();
  } else {
    disconnectSocket();
    await audioContext.suspend();
    resetPlayer();
  }
  if (recording) finishRecording();
  setControls("stopped");
  setStatus("Stopped");
}

function setJitter(jitterMs) {
  localStorage.setItem("studioAudioCaster.jitterMs", String(jitterMs));
  worklet?.port.postMessage({ jitterMs });
  if (legacyBuffer) {
    legacyBuffer.target = Math.round(sourceRate * jitterMs / 1000);
    if (legacyBuffer.available >= legacyBuffer.target) legacyBuffer.ready = true;
  }
}

jitter.addEventListener("change", () => setJitter(Number(jitter.value)));
function applyCodecSelection() {
  selectedCodec = codec.value === "opus" ? "opus" : "pcm";
  opusBitrateLabel.hidden = selectedCodec !== "opus";
  localStorage.setItem("studioAudioCaster.codec", selectedCodec);
}
codec.addEventListener("change", async () => {
  if (playing) await stop();
  applyCodecSelection();
});
opusBitrate.addEventListener("change", () => {
  localStorage.setItem("studioAudioCaster.opusBitrate", opusBitrate.value);
});
monitorMode.addEventListener("change", () => {
  worklet?.port.postMessage({ mode: monitorMode.value });
  resetPlayer();
});
for (const control of [eqLow, eqMid, eqMidFrequency, eqHigh]) {
  control.addEventListener("input", updateEqLabels);
}
eqToggle.addEventListener("click", () => {
  eqEnabled = !eqEnabled;
  eqToggle.textContent = eqEnabled ? "EQ on" : "EQ off";
  updateEqLabels();
  const savedCodec = localStorage.getItem("studioAudioCaster.codec");
  codec.value = savedCodec === "opus" ? "opus" : "pcm";
  const savedBitrate = localStorage.getItem("studioAudioCaster.opusBitrate");
  if ([64000, 96000, 128000, 192000, 256000, 320000].includes(Number(savedBitrate))) {
    opusBitrate.value = savedBitrate;
  }
  applyCodecSelection();
});
eqReset.addEventListener("click", () => {
  eqLow.value = "0";
  eqMid.value = "0";
  eqMidFrequency.value = "1200";
  eqHigh.value = "0";
  eqEnabled = true;
  eqToggle.textContent = "EQ on";
  updateEqLabels();
});
recordButton.addEventListener("click", () => {
  if (recording) finishRecording();
  else startRecording();
});
recordDownload.addEventListener("click", () => {
  if (!recordingUrl) return;
  const link = document.createElement("a");
  link.href = recordingUrl;
  link.download = `studio-audio-caster-${new Date().toISOString().replaceAll(":", "-")}.wav`;
  link.click();
});
button.addEventListener("click", () => start().catch(error => {
  setStatus(`Failed: ${error}`);
  setControls("stopped");
}));
pauseButton.addEventListener("click", () => pause().catch(error => {
  setStatus(`Pause failed: ${error}`);
}));
stopButton.addEventListener("click", () => stop().catch(error => {
  setStatus(`Stop failed: ${error}`);
}));
updateEqLabels();

let installPrompt;
window.addEventListener("beforeinstallprompt", event => {
  event.preventDefault();
  installPrompt = event;
  installButton.hidden = false;
});
installButton.addEventListener("click", async () => {
  if (!installPrompt) return;
  installPrompt.prompt();
  const choice = await installPrompt.userChoice;
  installPrompt = undefined;
  installButton.hidden = true;
  if (choice.outcome !== "accepted") {
    installNote.hidden = false;
    installNote.textContent = "Installation was cancelled.";
  }
});
window.addEventListener("appinstalled", () => {
  installButton.hidden = true;
  installNote.hidden = false;
  installNote.textContent = "Studio Audio Caster is installed.";
});
if ("serviceWorker" in navigator && window.isSecureContext) {
  navigator.serviceWorker.register("/service-worker.js").catch(() => {});
} else if (!window.isSecureContext) {
  installNote.hidden = false;
  installNote.textContent = "A browser-installable PWA requires HTTPS or localhost. On this private HTTP address, add a browser bookmark/home-screen shortcut manually.";
}

let lastAnalysisRender = 0;
function renderAnalysis(now) {
  if (playing && now - lastAnalysisRender >= 100) {
    document.querySelector("#stream-status").textContent = selectedCodec === "opus"
      ? `Opus · ${Number(opusBitrate.value) / 1000} kbit/s stereo · browser buffered`
      : `Lossless PCM · ${sourceRate / 1000} kHz stereo · ${jitter.value} ms buffer · ${browserUnderruns} underruns`;
    analyzer.render(now, sourceRate);
    updateRecordingStatus();
    lastAnalysisRender = now;
  }
  requestAnimationFrame(renderAnalysis);
}
requestAnimationFrame(renderAnalysis);
