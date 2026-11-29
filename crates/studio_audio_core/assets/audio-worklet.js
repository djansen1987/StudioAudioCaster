function monitorStereo(left, right, mode) {
  const mid = (left + right) * 0.5;
  const side = (left - right) * 0.5;
  switch (mode) {
    case "mid": return [mid, mid];
    case "side": return [side, -side];
    case "mono": return [mid, mid];
    case "left": return [left, left];
    case "right": return [right, right];
    default: return [left, right];
  }
}

class StudioAudioPlayer extends AudioWorkletProcessor {
  constructor(options) {
    super();
    this.sourceRate = options.processorOptions.sourceRate;
    this.mode = options.processorOptions.mode || "stereo";
    this.ratio = this.sourceRate / sampleRate;
    this.targetFrames = Math.round(this.sourceRate * options.processorOptions.jitterMs / 1000);
    this.capacity = Math.max(16384, Math.round(this.sourceRate * 0.12));
    this.left = new Float32Array(this.capacity);
    this.right = new Float32Array(this.capacity);
    this.write = 0;
    this.read = 0;
    this.available = 0;
    this.position = 0;
    this.ready = false;
    this.port.onmessage = ({ data }) => {
      if (data instanceof ArrayBuffer) {
        this.append(data);
      } else if (data.reset) {
        this.write = 0;
        this.read = 0;
        this.available = 0;
        this.position = 0;
        this.ready = false;
      } else if (data.jitterMs) {
        this.targetFrames = Math.round(this.sourceRate * data.jitterMs / 1000);
        if (this.available >= this.targetFrames) this.ready = true;
      } else if (data.mode) {
        this.mode = data.mode;
      }
    };
  }

  append(buffer) {
    const input = new Float32Array(buffer);
    for (let index = 0; index + 1 < input.length; index += 2) {
      this.left[this.write] = input[index];
      this.right[this.write] = input[index + 1];
      this.write = (this.write + 1) % this.capacity;
      if (this.available === this.capacity) this.read = (this.read + 1) % this.capacity;
      else this.available++;
    }
  }

  process(_inputs, outputs) {
    const output = outputs[0];
    if (!this.ready && this.available >= this.targetFrames) this.ready = true;
    for (let frame = 0; frame < output[0].length; frame++) {
      if (!this.ready || this.available < 2) {
        output[0][frame] = 0;
        output[1][frame] = 0;
        if (this.ready) {
          this.ready = false;
          this.port.postMessage({ underrun: true });
        }
        continue;
      }
      const base = Math.floor(this.position);
      const fraction = this.position - base;
      const indexA = (this.read + base) % this.capacity;
      const indexB = (indexA + 1) % this.capacity;
      const left = this.left[indexA] * (1 - fraction) + this.left[indexB] * fraction;
      const right = this.right[indexA] * (1 - fraction) + this.right[indexB] * fraction;
      [output[0][frame], output[1][frame]] = monitorStereo(left, right, this.mode);
      this.position += this.ratio;
      if (this.position >= 1) {
        const consumed = Math.floor(this.position);
        this.position -= consumed;
        this.read = (this.read + consumed) % this.capacity;
        this.available -= consumed;
      }
    }
    return true;
  }
}

registerProcessor("studio-audio-player", StudioAudioPlayer);
