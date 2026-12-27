# Prattle

Voice typing for the COSMIC™ desktop. Hold Super+D and talk, and the words appear at the cursor, in any app. Or tap
it, talk, and tap it again.

![Talking, with the text going into COSMIC Text Editor](docs/images/bubble.png)

- Speech is turned into text on your computer. Nothing you say is sent anywhere.
- The text shows while you talk. When you stop, it is checked once more and then inserted.
- Names and terms you list are spelled your way.
- "Comma", "period", "question mark", "new line" and "new paragraph" said aloud become punctuation.
- The shortcut is an ordinary COSMIC shortcut. Change it in Prattle or in COSMIC Settings.

![The Prattle window](docs/images/window.png)

## Install

Download `cosmic-ext-prattle_<version>_amd64.deb` from the
[releases page](https://github.com/kuiperbelt-dev/cosmic-ext-prattle/releases) and install it:

```sh
sudo apt install ./cosmic-ext-prattle_*_amd64.deb
```

It installs on Pop!_OS 24.04, Ubuntu 24.04 and Debian 13, or newer (amd64).

Open Prattle and press Download. That fetches the speech models (1.5 GB, once) from huggingface.co. Then press "Use
Super+D" for the shortcut. If that key is taken, the window says so.

## What it needs

- COSMIC on Wayland. There is no Flatpak: COSMIC does not let sandboxed apps insert text.
- A processor with AVX2 (2013 or later) and about 2 GB of free memory while you dictate. The rest of the time it uses about 30 MB.
- To use the graphics card: Vulkan and about 2.3 GB of free graphics memory, given back 10 seconds after you stop.
  Without it the processor does the work.
- No other input method, such as IBus or Fcitx, running at the same time.

## Good to know

- One dictation can be half an hour long.
- After a tap it stops by itself when you say nothing for 15 seconds, or after a minute of quiet.
- It does not listen in password fields.
- With no text field, nothing is typed (terminals aside). Open Prattle to copy the text.
- Speech is best in English. The word list and the spoken punctuation work in English only.
- In terminals a "new line" becomes a space, because a line break there would run the command.

## Build

Needs Rust, `just`, `cmake`, `glslc`, `libvulkan-dev`, `spirv-headers`, `libxkbcommon-dev` and `libespeak-ng1`.

```sh
just            # build
just test       # tests
just package    # .deb
```

`tools/build-deb.sh` builds the release package on Ubuntu 24.04. It needs a Rust toolchain newer than Ubuntu's.

## License

GPL-3.0-or-later. The speech models are by NVIDIA:
[Nemotron 3.5 ASR Streaming](https://huggingface.co/nvidia/nemotron-3.5-asr-streaming-0.6b) (OpenMDW-1.1) and
[Parakeet TDT v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) (CC BY 4.0).

COSMIC is a trademark of System76.
