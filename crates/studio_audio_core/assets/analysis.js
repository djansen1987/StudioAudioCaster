class StreamAnalyzer {
  constructor() {
    this.spectrumCanvas = document.querySelector("#spectrum");
    this.heatmapCanvas = document.querySelector("#heatmap");
    this.fftSize = 1024;
    this.mono = new Float32Array(this.fftSize);
    this.monoCount = 0;
    this.totalEnergy = 0;
    this.totalSamples = 0;
    this.phaseDot = 0;
    this.leftEnergy = 0;
    this.rightEnergy = 0;
    this.truePeak = 0;
    this.lastHeatmap = 0;
    this.heatmap = [];
    this.heatmapPixels = document.createElement("canvas");
    this.heatmapPixels.width = 80;
    this.heatmapPixels.height = 64;
    this.resizeCanvases();
    if ("ResizeObserver" in window) {
      this.resizeObserver = new ResizeObserver(() => this.resizeCanvases());
      this.resizeObserver.observe(this.spectrumCanvas);
      this.resizeObserver.observe(this.heatmapCanvas);
    }
    window.addEventListener("resize", () => this.resizeCanvases());
    document.addEventListener("fullscreenchange", () => {
      requestAnimationFrame(() => this.resizeCanvases());
    });
  }

  resizeCanvases() {
    const ratio = Math.min(window.devicePixelRatio || 1, 2);
    for (const canvas of [this.spectrumCanvas, this.heatmapCanvas]) {
      const bounds = canvas.getBoundingClientRect();
      const width = Math.max(320, Math.round(bounds.width * ratio));
      const height = Math.max(180, Math.round(bounds.height * ratio));
      if (canvas.width !== width || canvas.height !== height) {
        canvas.width = width;
        canvas.height = height;
      }
    }
  }

  update(samples) {
    for (let i = 0; i + 1 < samples.length; i += 2) {
      const left = samples[i];
      const right = samples[i + 1];
      const mono = (left + right) * 0.5;
      this.totalEnergy += mono * mono;
      this.totalSamples++;
      this.phaseDot += left * right;
      this.leftEnergy += left * left;
      this.rightEnergy += right * right;
      for (let quarter = 0; quarter < 4; quarter++) {
        const fraction = quarter / 4;
        const peakLeft = Math.abs(left + (right - left) * fraction);
        if (peakLeft > this.truePeak) this.truePeak = peakLeft;
      }
      this.mono[this.monoCount] = mono;
      this.monoCount = (this.monoCount + 1) % this.fftSize;
    }
  }

  reset() {
    this.totalEnergy = 0;
    this.totalSamples = 0;
    this.phaseDot = 0;
    this.leftEnergy = 0;
    this.rightEnergy = 0;
    this.truePeak = 0;
    this.heatmap.length = 0;
  }

  fft() {
    const real = new Float32Array(this.fftSize);
    const imag = new Float32Array(this.fftSize);
    real.set(this.mono.subarray(this.monoCount));
    real.set(this.mono.subarray(0, this.monoCount), this.fftSize - this.monoCount);
    let j = 0;
    for (let i = 1; i < this.fftSize; i++) {
      let bit = this.fftSize >> 1;
      while (j & bit) {
        j ^= bit;
        bit >>= 1;
      }
      j ^= bit;
      if (i < j) {
        const value = real[i];
        real[i] = real[j];
        real[j] = value;
      }
    }
    for (let length = 2; length <= this.fftSize; length <<= 1) {
      const angle = -2 * Math.PI / length;
      for (let start = 0; start < this.fftSize; start += length) {
        for (let offset = 0; offset < length / 2; offset++) {
          const cos = Math.cos(angle * offset);
          const sin = Math.sin(angle * offset);
          const even = start + offset;
          const odd = even + length / 2;
          const tr = cos * real[odd] - sin * imag[odd];
          const ti = sin * real[odd] + cos * imag[odd];
          real[odd] = real[even] - tr;
          imag[odd] = imag[even] - ti;
          real[even] += tr;
          imag[even] += ti;
        }
      }
    }
    const output = new Float32Array(this.fftSize / 2);
    for (let i = 0; i < output.length; i++) {
      output[i] = 20 * Math.log10(Math.hypot(real[i], imag[i]) / this.fftSize + 1e-7);
    }
    return output;
  }

  render(now, sampleRate) {
    const rms = Math.sqrt(this.totalEnergy / Math.max(1, this.totalSamples));
    const lufs = 20 * Math.log10(rms + 1e-9) - 0.691;
    const peakDb = 20 * Math.log10(this.truePeak + 1e-9);
    const phaseDenominator = Math.sqrt(this.leftEnergy * this.rightEnergy);
    const phase = phaseDenominator > 1e-9 ? this.phaseDot / phaseDenominator : 0;
    document.querySelector("#meter-lufs").textContent = `${lufs.toFixed(1)} LUFS`;
    document.querySelector("#meter-peak").textContent = `${peakDb.toFixed(1)} dBFS`;
    document.querySelector("#meter-phase").textContent = phase.toFixed(2);

    const spectrum = this.fft();
    const spectrumContext = this.spectrumCanvas.getContext("2d");
    const width = this.spectrumCanvas.width;
    const height = this.spectrumCanvas.height;
    const plot = { left: 48, top: 18, width: width - 64, height: height - 52 };
    spectrumContext.fillStyle = "#0d1110";
    spectrumContext.fillRect(0, 0, width, height);
    spectrumContext.font = "12px system-ui";
    spectrumContext.fillStyle = "#7f9185";
    for (const db of [-90, -60, -30, 0]) {
      const y = plot.top + (1 - (db + 90) / 90) * plot.height;
      spectrumContext.strokeStyle = "rgba(126, 145, 132, .18)";
      spectrumContext.beginPath();
      spectrumContext.moveTo(plot.left, y);
      spectrumContext.lineTo(plot.left + plot.width, y);
      spectrumContext.stroke();
      spectrumContext.fillText(`${db} dB`, 5, y + 4);
    }
    const frequencyLabels = [30, 100, 300, 1000, 3000, 10000, 20000];
    for (const frequency of frequencyLabels.filter(value => value <= sampleRate / 2)) {
      const x = plot.left
        + Math.log(frequency / 30) / Math.log((sampleRate / 2) / 30) * plot.width;
      spectrumContext.fillText(
        frequency >= 1000 ? `${frequency / 1000}k` : `${frequency}`,
        x - 10,
        height - 10
      );
    }
    const gradient = spectrumContext.createLinearGradient(0, plot.top + plot.height, 0, plot.top);
    gradient.addColorStop(0, "#264f36");
    gradient.addColorStop(.55, "#78d89a");
    gradient.addColorStop(1, "#f1e76a");
    spectrumContext.beginPath();
    spectrumContext.moveTo(plot.left, plot.top + plot.height);
    for (let x = 0; x < plot.width; x++) {
      const frequency = 30 * Math.pow((sampleRate / 2) / 30, x / plot.width);
      const index = Math.min(spectrum.length - 1, Math.floor(frequency * this.fftSize / sampleRate));
      const level = Math.max(0, Math.min(1, (spectrum[index] + 90) / 90));
      const pointX = plot.left + x;
      const pointY = plot.top + plot.height * (1 - level);
      if (x === 0) spectrumContext.lineTo(pointX, pointY);
      else spectrumContext.lineTo(pointX, pointY);
    }
    spectrumContext.lineTo(plot.left + plot.width, plot.top + plot.height);
    spectrumContext.closePath();
    spectrumContext.fillStyle = gradient;
    spectrumContext.globalAlpha = .75;
    spectrumContext.fill();
    spectrumContext.globalAlpha = 1;
    spectrumContext.strokeStyle = "#a9f5c6";
    spectrumContext.lineWidth = 2;
    spectrumContext.shadowColor = "#78d89a";
    spectrumContext.shadowBlur = 8;
    spectrumContext.stroke();
    spectrumContext.shadowBlur = 0;

    if (now - this.lastHeatmap > 250) {
      const bins = new Uint8Array(64);
      for (let x = 0; x < bins.length; x++) {
        const frequency = 30 * Math.pow((sampleRate / 2) / 30, x / bins.length);
        const index = Math.min(spectrum.length - 1, Math.floor(frequency * this.fftSize / sampleRate));
        bins[x] = Math.max(0, Math.min(255, (spectrum[index] + 90) / 90 * 255));
      }
      this.heatmap.push(bins);
      if (this.heatmap.length > 80) this.heatmap.shift();
      this.lastHeatmap = now;
    }

    const heatmapContext = this.heatmapCanvas.getContext("2d");
    const heatmapPlot = {
      left: 48,
      top: 18,
      width: this.heatmapCanvas.width - 64,
      height: this.heatmapCanvas.height - 52
    };
    heatmapContext.fillStyle = "#0d1110";
    heatmapContext.fillRect(0, 0, this.heatmapCanvas.width, this.heatmapCanvas.height);
    const pixelContext = this.heatmapPixels.getContext("2d");
    const image = pixelContext.createImageData(80, 64);
    this.heatmap.forEach((column, columnIndex) => {
      for (let row = 0; row < column.length; row++) {
        const value = column[row] / 255;
        const pixel = ((63 - row) * 80 + columnIndex) * 4;
        image.data[pixel] = Math.round(35 + value * 215);
        image.data[pixel + 1] = Math.round(75 + value * 155);
        image.data[pixel + 2] = Math.round(60 + value * 80);
        image.data[pixel + 3] = 255;
      }
    });
    pixelContext.putImageData(image, 0, 0);
    heatmapContext.save();
    heatmapContext.imageSmoothingEnabled = true;
    heatmapContext.imageSmoothingQuality = "high";
    heatmapContext.drawImage(
      this.heatmapPixels,
      heatmapPlot.left,
      heatmapPlot.top,
      heatmapPlot.width,
      heatmapPlot.height
    );
    heatmapContext.restore();
    heatmapContext.font = "12px system-ui";
    heatmapContext.fillStyle = "#7f9185";
    for (const value of [0, 1, 5, 10, 20]) {
      const x = heatmapPlot.left + heatmapPlot.width * value / 20;
      heatmapContext.fillText(`${value === 20 ? "now" : `-${20 - value}s`}`, x - 10, this.heatmapCanvas.height - 10);
    }
    for (const frequency of [100, 1000, 5000, 10000, 20000].filter(value => value <= sampleRate / 2)) {
      const normalized = Math.log(frequency / 30) / Math.log((sampleRate / 2) / 30);
      heatmapContext.fillText(
        frequency >= 1000 ? `${frequency / 1000}k` : `${frequency}`,
        5,
        heatmapPlot.top + heatmapPlot.height * (1 - normalized) + 4
      );
    }
  }
}

document.querySelectorAll("[data-expand]").forEach(button => {
  button.addEventListener("click", async () => {
    const pane = button.closest(".analysis-pane");
    if (document.fullscreenElement === pane) {
      await document.exitFullscreen();
    } else if (pane.requestFullscreen) {
      await pane.requestFullscreen();
    }
  });
});
