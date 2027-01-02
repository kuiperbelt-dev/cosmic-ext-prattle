<img src="https://raw.githubusercontent.com/kuiperbelt-dev/cosmic-ext-prattle/main/res/dev.kuiperbelt.Prattle.svg" alt="" width="96" align="right">

# Prattle

Voice typing in any app. The AI model runs on your own computer, on GPU or CPU, so nothing you say leaves it.

[kuiperbelt.dev/prattle](https://kuiperbelt.dev/prattle/) · [What's new](https://github.com/kuiperbelt-dev/cosmic-ext-prattle/blob/main/CHANGELOG.md)

![Talking, with the text going into COSMIC Text Editor](https://raw.githubusercontent.com/kuiperbelt-dev/cosmic-ext-prattle/main/docs/images/bubble.png)

Hold Super+D and talk. You see the text while you talk, and when you stop, it's checked once more and inserted at the cursor.

## Install

For Pop!_OS, Ubuntu 24.04 or newer, Debian 13, and Fedora 44 and 45, on 64-bit Intel and AMD processors. Prattle needs COSMIC.

On Pop!_OS, Ubuntu and Debian, add my package source once, and you get updates with the rest of your system:

```sh
wget https://apt.kuiperbelt.dev/kuiperbelt-archive.deb
sudo apt install ./kuiperbelt-archive.deb
sudo apt update
sudo apt install cosmic-ext-prattle
```

After that all my apps are in COSMIC Store too.

On Fedora:

```sh
sudo curl -Lo /etc/yum.repos.d/kuiperbelt.repo \
  https://dnf.kuiperbelt.dev/kuiperbelt.repo
sudo dnf install cosmic-ext-prattle
```

To install without the package source, download the `.deb` from the [releases page](https://github.com/kuiperbelt-dev/cosmic-ext-prattle/releases), open a terminal in that folder and run `sudo apt install ./cosmic-ext-prattle_*_amd64.deb`. The Fedora `.rpm` is on the same page.

You also need:

- a processor with AVX2 (2013 or later) and about 2 GB of free memory while you talk. The rest of the time Prattle uses about 30 MB.
- for the graphics card, Vulkan and about 2.3 GB of free graphics memory. Without it the processor does the work.

## First steps

1. Open Prattle and press **Download**. That gets the speech models, 1.5 GB, once.
2. Press **Use Super+D**. If something else already has that key, the window says so.
3. Hold Super+D and talk, or tap it, talk, and tap it again. A tone tells you when it starts and stops listening. **Sounds** in the window turns that off.

Say "comma", "period", "question mark", "new line" or "new paragraph" to get one. Put names and terms it gets wrong into **Your words**, and they are spelled your way.

## Known limits

- It works best in English. The word list and spoken punctuation work in English only, and so does the app.
- One dictation can be half an hour long.
- After a tap, it stops by itself when you say nothing for 15 seconds, or after a minute of quiet.
- It doesn't listen in password fields.
- If there's no text field to type into, or you press **Discard**, the text is kept in the Prattle window for you to copy, until Prattle stops.
- In a terminal, "new line" becomes a space, because a line break would run the command.
- It doesn't work while IBus or Fcitx is running.
- There's no Flatpak. COSMIC doesn't let sandboxed apps insert text.

## Privacy and files

Prattle doesn't collect anything, and what you say stays on your computer. The only thing it downloads is the speech models, from huggingface.co.

| Where | What |
|---|---|
| `~/.config/cosmic/dev.kuiperbelt.Prattle/` | Settings and your words |
| `~/.local/share/cosmic-ext-prattle/models/` | The speech models |
| `~/.cache/cosmic-ext-prattle/` | Compiled programs for the graphics card |

To remove Prattle, run `cosmic-ext-prattle keys remove` first, so Super+D does again what it did before. Then `sudo apt remove cosmic-ext-prattle`, and delete the models folder.

## Build it yourself

You need a current stable [Rust](https://rustup.rs) and these packages:

```sh
sudo apt install build-essential just pkg-config cmake glslc libvulkan-dev spirv-headers \
  libxkbcommon-dev libwayland-dev libespeak-ng1
git clone https://github.com/kuiperbelt-dev/cosmic-ext-prattle
cd cosmic-ext-prattle
just build-release
sudo just install
```

## Feedback and contributing

My apps don't phone home, so I only know what you tell me. What broke, what's missing, what gets on your nerves? [Send feedback](https://kuiperbelt.dev/feedback/) or open an [issue](https://github.com/kuiperbelt-dev/cosmic-ext-prattle/issues). Tell me if you like something, too.

If you like to tinker, it's all here. Take Prattle apart, build your own version, send me a pull request. [docs/DESIGN.md](https://github.com/kuiperbelt-dev/cosmic-ext-prattle/blob/main/docs/DESIGN.md) explains how it works inside.

## License

[GPL-3.0-or-later](https://github.com/kuiperbelt-dev/cosmic-ext-prattle/blob/main/LICENSE). [THIRD-PARTY-LICENSES.md](https://github.com/kuiperbelt-dev/cosmic-ext-prattle/blob/main/THIRD-PARTY-LICENSES.md) lists everything built into it.

The speech models are by NVIDIA: [Nemotron 3.5 ASR Streaming](https://huggingface.co/nvidia/nemotron-3.5-asr-streaming-0.6b) (OpenMDW-1.1) and [Parakeet TDT v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) (CC BY 4.0). Prattle downloads the GGUF versions of them from [handy-computer](https://huggingface.co/handy-computer).

COSMIC is a trademark of System76, Inc. Prattle is an independent project and is not affiliated with or endorsed by System76.

This project was written with substantial help from AI coding tools, and reviewed and tested by a human.
