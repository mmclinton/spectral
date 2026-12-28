# <img src="./assets/spectral.png" alt="" height="28"> Spectral

**Real-time microphone noise suppression for Linux.**

Spectral runs a microphone you choose through the RNNoise neural network and exposes the result as a native PipeWire virtual mic. Any application — your browser, a chat client, OBS — can select it like any other input. Keyboard clatter, fans, and room tone go; your voice stays.

[RNNoise](https://arxiv.org/pdf/1709.08243) is a hybrid DSP and neural-network noise suppressor by Jean-Marc Valin, developed at Mozilla and published through Xiph.Org.

## Features

- Real-time RNNoise denoising, with a voice-activity gate you can dial from off (denoise only) to strict
- A native PipeWire virtual mic that any application can select, and that can be your system's default input if you want it to
- A built-in voice test — record yourself and compare original against filtered
- Optional voice-processing switches, off by default: a rumble filter and automatic volume leveling
- Settings persist across restarts, and your device is remembered by name, so it survives reboots and PipeWire restarts
- A headless CLI that covers everything but the voice test, so day-to-day use does not require the GUI

## Requirements

- Linux with **PipeWire** and its session manager, **WirePlumber**
- Wayland or X11
- x86_64 or aarch64, both confirmed working

## Installation

Spectral installs through Nix, from the flake in this repository or as `spectral-mic` in nixpkgs; [docs/INSTALLATION.md](docs/INSTALLATION.md) has the commands.

## Usage

1. Launch the GUI: `spectral` (the daemon starts automatically)
2. Select your microphone from the list
3. Adjust the voice threshold: higher values gate more strictly on voice activity
4. Optionally turn on the rumble filter or auto level
5. Click "Turn on" to create the virtual mic
6. Select the virtual mic in your application by its name (default "Spectral-Mic"), or turn on "System Default Mic" so that applications which follow your system's default input use it

While the virtual mic is on, changed settings wait until you click "Apply". The window marks each one with the value it had.

> [!NOTE]
> Everything except the voice test is also available from the terminal. The full reference is in [docs/CLI.md](docs/CLI.md).

## Screenshot

<div align="center">
  <img src="./assets/screenshot.png" width="820" alt="Spectral's main window: a large On at the top beside the microphone that feeds Spectral-Mic and a Turn off button, then the voice threshold slider, the list of microphones next to the virtual mic's name and three switches, a voice test with its original and filtered recordings, and an Apply button at the bottom">
</div>

## How it works

A background daemon owns all the audio work: it captures your chosen device, downmixes to mono, and runs each 10 ms frame through its DSP chain — RNNoise denoising, the voice gate, and any optional stage you switch on — before feeding a PipeWire virtual source node, the microphone other applications see. The GUI and the CLI are thin clients over a Unix socket, holding no audio state of their own, and because the daemon owns every PipeWire object it creates, the virtual mic disappears cleanly when the daemon stops. For the chain and its order, the module map, the real-time constraints, and the IPC protocol, see [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Help

Devices that don't show up, applications that don't offer the virtual mic, multi-channel interfaces, and the current known limitations are covered in [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md).

## Alternatives

If you're coming from **NoiseTorch**: it solved this problem for PulseAudio and is no longer maintained. Spectral targets PipeWire natively rather than loading PulseAudio modules, and adds a daemon with both a GUI and a CLI. Same core idea, same RNNoise denoiser.

**[EasyEffects](https://github.com/wwmm/easyeffects)** is a broader audio-effects suite that can do far more than noise suppression, including on output — which Spectral deliberately does not do. If you already run EasyEffects and are happy with it, you don't need this.

## Privacy

All processing happens on your machine. Spectral makes no network connections and has no telemetry. The only audio it writes to disk is the voice-test recordings you start yourself ([where they are kept](docs/TROUBLESHOOTING.md#where-are-my-voice-test-recordings)).

## Contributing

Bug reports and patches are welcome as [issues](https://github.com/mmclinton/spectral/issues) and pull requests on GitHub; see [docs/CONTRIBUTING.md](docs/CONTRIBUTING.md) for the build, the required checks, and the commit conventions, and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for a map of the codebase. What makes a bug report useful is listed under [Reporting a bug](docs/TROUBLESHOOTING.md#reporting-a-bug).

## License

Spectral is licensed under the GPL-3.0-only (see [LICENSE](LICENSE)). Third-party components shipped in the binaries, including the embedded interface font, are attributed in [THIRD-PARTY.md](THIRD-PARTY.md).
