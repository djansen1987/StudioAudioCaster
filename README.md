# Studio Audio Caster

Studio Audio Caster is a lightweight Windows VST3 stereo transmitter for DAWs and compatible VST3 hosts. The `nice-plug` plugin passes the configured Stereo Out, master bus, or monitor bus through unchanged and publishes it to three independent LAN outputs:

- a browser player over WebSocket and Web Audio
- 24-bit live PCM WAV and FLAC streams
- Ogg Opus web streaming at 64-320 kbit/s
- stereo 16-bit PCM VBAN over UDP

The audio callback only performs non-blocking pushes to an SPSC `rtrb` queue. Tokio networking, protocol encoding, allocation, and error handling run in a background thread.

## Installation

1. Download the Windows installer or VST3 artifact produced by `.github/workflows/build.yml`.
2. Prefer running `StudioAudioCaster-Setup-<version>-x64.exe`. For a manual installation, copy the `studio_audio_caster.vst3` bundle to:
   - `C:\Program Files\Common Files\VST3`
3. Rescan plug-ins in your VST3 host.
4. Insert **Studio Audio Caster**:
   - on **Stereo Out** for a normal master stream, or
   - on a Control Room or monitor output where supported by the host routing configuration.

Keep the plug-in active while clients are connected. Opening the plug-in editor is not required for streaming.

The installer places the bundle in `C:\Program Files\Common Files\VST3` and replaces the existing bundle during an update. Close your DAW before updating; Windows Restart Manager detects a plugin DLL that is still loaded.

Installation includes an optional firewall task on the **Private** network profile. The task is unchecked by default; if selected, a setup page asks for the Studio Audio Caster TCP port (`8890` by default). Updates refresh only the installer-owned rule, and uninstall removes that rule. The selected firewall port must match the custom HTTP port configured in the plugin.

## Web player

The plugin detects a private LAN IPv4 address and displays:

```text
http://<LAN-IP>:8890
```

Open this URL on another device, choose the jitter buffer, and press **Start playback**. The selectable buffers are 30, 60, and 120 ms. On secure origins the player uses an embedded AudioWorklet. A plain `http://<LAN-IP>` page is not a secure context on most phones, so those browsers automatically use a Web Audio compatibility player instead. Both modes perform linear resampling when the browser output rate differs from the host sample rate.

The editor also renders a QR code and copyable player/FLAC URLs.

The web player can switch between lossless 32-bit float PCM and Ogg Opus. The selected codec and Opus bitrate are remembered in browser local storage. Opus uses the bundled native libopus encoder and is exposed at `/stream.opus?bitrate=<64000..320000>`.

## Lossless streams

The same server exposes:

- `http://<LAN-IP>:8890/stream.flac`
- `http://<LAN-IP>:8890/stream.wav`
- `http://<LAN-IP>:8890/health`

FLAC and WAV are live 24-bit stereo chunked streams at the current host sample rate. They are not seekable files.

For Music Assistant, add the `/stream.flac` URL as a network stream. A provider/player must accept an indefinite chunked audio response. Some devices buffer live HTTP streams for 1-2 seconds independently of the plugin; this cannot be eliminated without risking underruns. The plugin itself emits bounded PCM chunks continuously and FLAC in short blocks. Use `/stream.wav` as the simpler PCM alternative when supported. For the web player, selecting 30 ms gives the lowest plugin-side latency at the cost of reduced Wi-Fi tolerance.

## VBAN

Enable **VBAN TX** in the editor and configure:

- destination IPv4 address
- destination port, default `6980`
- stream name

The transmitter sends 256-frame stereo 16-bit PCM packets with a 28-byte VBAN header. Stream names are normalized to a maximum of 16 printable ASCII characters. The configured host sample rate must be one of the standard VBAN sample rates.

VBAN and HTTP settings are applied when the host reactivates the plug-in, for example when transport/audio processing is restarted or the plug-in is reloaded.

## LAN access and security

The HTTP server binds to `0.0.0.0` by default, so every device that can reach the host on the selected TCP port can retrieve the player and audio streams. There is intentionally no authentication for local Music Assistant, Sonos-compatible bridges, TVs, and mobile browsers.

- Do not port-forward `8890`.
- Do not expose the port on an untrusted network.
- Restrict the Windows Firewall rule to trusted/private networks if possible.

Each client has a bounded queue. A slow client drops stale audio or is disconnected; it never blocks the host audio processing.

Runtime lifecycle and configuration errors are written to one rotating log at:

```text
%LOCALAPPDATA%\StudioAudioCaster\studio-audio-caster.log
```

The current log is limited to 512 KiB and one previous file is retained, so normal production use cannot create an unlimited number of log files. The plug-in UI provides a copyable log path.

## Troubleshooting

### No LAN address or QR opens localhost

Verify that a private IPv4 address (`10.x.x.x`, `172.16-31.x.x`, or `192.168.x.x`) is present on a connected adapter. VPN and virtual adapters may need to be disabled to make the desired adapter selected. Reopen the editor to refresh address detection.

### Browser cannot connect

- Confirm the Web Server toggle is enabled.
- Confirm your VST3 host has activated the plug-in.
- Run the installer with its private-network firewall task, or allow TCP `8890` manually through Windows Firewall.
- Verify the displayed port is not used by another application or another plugin instance.

### Stream starts with silence or has gaps

Increase the browser jitter buffer to 120 ms. The host and encoder counters in the editor show input drops and lagging-client drops separately. If input drops are increasing, reduce other host load or increase the fixed internal SPSC capacity in a future release.

### FLAC is rejected by a device

The endpoint is an indefinite live stream, not a complete FLAC file. Try `/stream.wav`, add an intermediate compatible Music Assistant provider, or confirm that the device accepts chunked live HTTP audio.

## Build

Requirements:

- Windows with the MSVC C++/Windows SDK environment
- Rust 1.95 or newer (the repository toolchain pins 1.95.0)
- Inno Setup 6 for building the installer

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask bundle studio_audio_caster --release
iscc.exe "/DMyAppVersion=0.1.20" "installer\StudioAudioCaster.iss"
```

For an unattended install, add `/VERYSILENT /NORESTART`. The firewall port is currently an interactive setup choice, so use the installer UI when selecting the firewall task for a custom port.

The VST3 bundle is written to:

```text
target\bundled\studio_audio_caster.vst3
target\installer\StudioAudioCaster-Setup-0.1.20-x64.exe
```

## Architecture

- **`studio_audio_plugin`**: nice-plug VST3 wrapper, persisted parameters, and nice-plug-egui editor
- **`studio_audio_core`**: SPSC ownership, Tokio runtime, bounded broadcast queues, HTTP/WebSocket, FLAC/WAV, and VBAN
- **`xtask`**: nice-plug bundle command

Audio blocks are copied by `process()` into a fixed-capacity lock-free SPSC ring. The sole background consumer creates fixed bounded broadcasts for the output tasks. No network, mutex, formatting, or allocation work is reachable from the callback.

The test suite checks stereo ordering, ring overrun, LAN selection, 24-bit WAV headers, VBAN framing, VBAN UDP transmission, FLAC decoding with an independent decoder, and live local HTTP serving.

## Licensing and references

This project is MIT licensed. `nice-plug` is ISC licensed and is used as the actively maintained community successor to NIH-plug. Protocol compatibility was informed by `inGyni/vban-tx` and `billythehippo/vban-1`; no source from those projects is copied into this implementation.
