<div align="center">

<img src="packaging/snowy.svg" width="88" alt="">

# Snowy

**Say it. It's done.**

A small glass prompt at the top of your Linux desktop. Tell it what you want in plain words, by voice or keyboard, and it does it on your computer.

[![Tests](https://github.com/parthibdebnath/snowy/actions/workflows/ci.yml/badge.svg)](https://github.com/parthibdebnath/snowy/actions/workflows/ci.yml)
![Beta](https://img.shields.io/badge/release-beta-8a63d2)
![Linux X11](https://img.shields.io/badge/Linux-X11%20·%20x86--64-3b78d8)
![MIT](https://img.shields.io/badge/licence-MIT-2aa198)

<img src="docs/images/tidy.webp" width="820" alt="Asking Snowy to sort the Downloads folder. It shows the command it wants to run, waits for Allow, and sorts eight files into four folders">

<sub>"Sort my downloads into folders by type." One sentence, one click.</sub>

</div>

```sh
curl -fsSL https://raw.githubusercontent.com/parthibdebnath/snowy/main/install.sh | bash
```

Then press **Super+S** and say what you want. [What you need](#what-you-need) · [Other ways to install](#install)

---

## Why Snowy

You know what you want. The slow part is everything in between: finding the window, the menu, the folder, the command.

| Without Snowy | With Snowy |
|---|---|
| Open the file manager, make four folders, select, drag, repeat | "Sort my downloads into folders by type" |
| Type, delete the "um", fix the day, add the commas | Say it the way you talk. It writes it the way you meant |
| Hunt for a window behind six others and drag it to a corner | "Put the terminal on the right half" |
| Open a browser, five tabs, compare | "Pick a graphics card under 400 dollars" |

- **It acts, not just answers.** Files, windows, apps, terminals, mouse and keyboard.
- **Simple things are instant.** "New tab" never waits for a model.
- **It asks first when it matters.** And it cannot permanently delete your files with a command it runs.
- **Your voice stays home.** Speech becomes text on your own computer.
- **Nothing in the background.** A 5 MB native program, gone when you are done with it.

---

## See it work

These are real recordings of the beta on a demo desktop with made-up files. Requests are typed here so that you can read them; speaking works the same way.

### 1. Clean up a mess of files

> **"Sort my downloads into folders by type"**

| Before | After |
|---|---|
| <img src="docs/images/before.png" alt="Eight mixed files in Downloads"> | <img src="docs/images/after.png" alt="Four tidy folders: Images, Music, PDFs, Spreadsheets"> |

Moving files is worth a second look, so Snowy shows you exactly what it is about to run:

<p align="center"><img src="docs/images/approval.png" width="620" alt="An approval card with the full command and the buttons Don't Allow and Allow"></p>

Then it tells you what happened: *"I sorted your 8 downloads into four folders: PDFs (3 files), Images (3 screenshots), Music (1) and Spreadsheets (1)."*

### 2. Dictate like a human, read like a writer

> **"Type hi sam um can we meet thursday uh no tuesday at 3 to go over the garden plans, i'll bring the seed list and uh coffee, thanks, robin"**

<p align="center"><img src="docs/images/dictate.webp" width="820" alt="A rambling sentence becomes a finished note in the text editor"></p>

What lands at your cursor:

```
Hi Sam,

Can we meet Tuesday at 3 to go over the garden plans? I'll bring the seed list and coffee.

Thanks,
Robin
```

The "um"s are gone, Thursday became Tuesday, and it is laid out as a message. It works wherever your cursor is, and it never presses send.

### 3. Drive your desktop without touching it

> **"Open a terminal"** · **"Put this on the left half"** · **"Switch to files"** · **"Put this on the right half"** · **"New tab"**

<p align="center"><img src="docs/images/instant.webp" width="820" alt="A terminal opens and tiles left, the file manager tiles right, a window is minimized and a new tab opens"></p>

Commands like these are recognised on your computer and carried out at once. No model, no waiting, no tokens. Chain them too: "new tab, then press control L".

### 4. Get an answer without opening a browser

> **"Pick a graphics card for 1440p gaming under 400 dollars, and say why"**

<p align="center"><img src="docs/images/answer.png" width="620" alt="A short recommendation with a reason, a price range and what was not checked"></p>

Short, with a reason, and honest about what it did not check. It can search the web when it needs to.

### 5. Make something from nothing

> **"Make a packing checklist for a 3 day hike and save it in my documents"**

<p align="center"><img src="docs/images/light.png" width="620" alt="Snowy in light mode, saying where the checklist was saved"></p>

The file is there, ready to open. (And yes, there is a light mode. It follows your desktop.)

### More to try

| Say | What happens |
|---|---|
| "How much free disk space is there?" | Looks it up and tells you |
| "Minimize the editor and go to the terminal on the top right" | Two windows, one breath |
| "Find the PDF about Lisbon and open it" | Searches, then opens it |
| "Rename these screenshots by date" | Shows the plan, asks, does it |
| "Go to my project and run the tests" | Opens a terminal you can watch |
| "What does this error on my screen mean?" | Asks to look, then explains |
| "Actually, stop at five" | Changes course in the middle of a task |
| "Never mind" | Stops |

---

## You stay in charge

<p align="center"><img src="docs/images/permission.png" width="620" alt="Let Snowy use your mouse and keyboard? Lasts until you close Snowy, and 5 minutes more"></p>

- **No permanent deletes.** Commands Snowy runs are wrapped in a kernel-level guard that turns deleting your files into moving them to the Trash, and saves the old version of a file before it is replaced.
- **Risky means ask.** Moving files, killing programs, sending things out: you see the real command, and "Don't Allow" is the default.
- **Eyes and hands need permission.** Looking at the screen and using the mouse and keyboard are asked for separately, and the permission runs out by itself.
- **Off limits.** Password managers and the Trash window are closed to its mouse and keyboard.
- **Your password is yours.** Administrator commands open a terminal where *you* type it.
- **A full record.** Every action is written to `~/.local/state/snowy/activity.jsonl`, on your computer only. That includes text you dictate.

**Where the guard ends.** It covers commands Snowy runs itself. It does not cover commands typed into a terminal window, a coding agent Snowy opens for you, bytes changed inside a file without replacing it, or work done by other programs that are already running. For those there are only Snowy's rules and the approval card. This is a beta: keep backups, as you should anyway.

## Your privacy

| | |
|---|---|
| **Your voice** | Turned into text on your computer. The sound is never sent anywhere |
| **Your requests** | Sent as text to Claude, along with the titles of your open windows and whatever the task needs, such as the output of a command |
| **Your screen** | Seen only if you allow it. The picture then goes to Claude |
| **Simple commands** | Never leave the computer |
| **While locked** | What is heard is thrown away |

<p align="center"><img src="docs/images/listening.png" width="620" alt="The prompt, listening"></p>

While Snowy is open it is listening. Talk that was not meant for it is ignored, but is still sent as text to find that out, so mute it with the microphone button or close it before a long conversation.

---

## What you need

- **Linux on X11, with a 64-bit Intel or AMD processor**, and glibc 2.35 or later (Ubuntu 22.04, Linux Mint 21, Debian 12, Fedora 36 or newer). Wayland, ARM, Windows and macOS are not supported yet.
- **[Claude Code](https://code.claude.com), installed and signed in.** Snowy uses your own subscription for everything that needs thinking, and that counts towards your plan's limits. Simple commands do not.
- **For voice:** any microphone your computer knows, and 900 MB of free disk space for the speech model (English). No microphone? An Android 11+ phone on USB works, with USB debugging on and `adb` installed.

The shortcut is set up for you on **Cinnamon, GNOME and Xfce**. On other desktops, bind a key to `snowy toggle`.

> Snowy is developed on Linux Mint with Cinnamon. Other desktops have had far less testing. If something is off on yours, run `snowy doctor` and [open an issue](https://github.com/parthibdebnath/snowy/issues).

## Install

**One line,** for your user only, no root:

```sh
curl -fsSL https://raw.githubusercontent.com/parthibdebnath/snowy/main/install.sh | bash
```

Without voice, and without the 520 MB download:

```sh
curl -fsSL https://raw.githubusercontent.com/parthibdebnath/snowy/main/install.sh | bash -s -- --no-voice
```

**Debian, Ubuntu, Mint:** get the `.deb` from [Releases](https://github.com/parthibdebnath/snowy/releases), then

```sh
sudo apt install ./snowy_*_amd64.deb
snowy setup
```

**From source,** with Rust and a C compiler:

```sh
git clone https://github.com/parthibdebnath/snowy && cd snowy
./install.sh --source
```

**Check that all is well:** `snowy doctor`

**Remove it:** `snowy setup --undo` puts your desktop's shortcuts back and deletes the speech model. Then delete `~/.local/bin/snowy`, or run `sudo apt remove snowy`. From a checkout, `./uninstall.sh` does both, and `--purge` also deletes settings and the activity log.

## Using it

| | |
|---|---|
| **Super+S** | Open and listen. Again to send at once, or to close if nothing was said |
| **Just stop talking** | Sends the request. Dictation waits longer, so there is time to think |
| **Return** | Send at once |
| **"Stop", "never mind"** | Stop what it is doing |
| **"Close Snowy", "goodbye", Esc, ×** | Close |
| **Microphone button** | Stop and start listening without closing |

From a script or a terminal: `snowy ask "center this window"`.

## Make it yours

Every setting can be changed with one command, and takes effect at once:

```sh
snowy config                                       # show them all, with explanations
snowy config shortcut "<Ctrl><Alt>space"           # another shortcut
snowy config instructions "Sign my emails with Robin"
snowy config appearance light                      # or dark, or auto
snowy config --reset shortcut                      # back to the default
```

| Setting | Default | |
|---|---|---|
| `shortcut` | `<Super>s` | The keys that open Snowy |
| `appearance` | `auto` | `auto`, `dark` or `light` |
| `animations` | `true` | Also off when your desktop's animations are |
| `instructions` | | Standing instructions in plain words |
| `model`, `effort` | `claude-sonnet-5-6`, `low` | Which model thinks, and how hard: `low`, `medium`, `high` |
| `voice` | `true` | Listen while open |
| `microphone` | | Empty: the computer's, else a phone's. Or `computer`, `phone`, a source name from `pactl`, or a phone's serial number |
| `send_after_pause` | `true` | Off: wait for Return |
| `pause_seconds` | `1.2` | Silence that ends a request |
| `dictation_pause_seconds` | `4` | Silence that ends a dictated text |
| `instant_commands` | `true` | Do simple commands without the model |
| `instant_pause_seconds` | `0.25` | Raise it if you get cut off |
| `terminal` | | Empty: the best one installed |
| `input_minutes` | `5` | How long mouse and keyboard permission outlasts the panel |
| `forget_after_minutes` | `10` | How long a closed conversation can be picked up again |
| `command_timeout_seconds` | `120` | How long one command may run |
| `max_steps` | `40` | How many actions one request may take |
| `claude_path` | | Where the `claude` command is, if it is not found |

They are kept in `~/.config/snowy/config.json`.

## Questions

**What does it cost?** Snowy is free and open source. Thinking uses your own Claude subscription. `snowy tokens` shows how much it has used today, this week and in all.

**Is it running all the time?** No. The shortcut starts it, and it exits some minutes after you close it. The speech recogniser takes about 800 MB of memory while in use and gives it back after five silent minutes.

**Can I use my own microphone or app from elsewhere?** Yes, see [Calling Snowy from another device](docs/REMOTE.md).

**It does not work on my setup.** Start with `snowy doctor`. If you use a coding agent, point it at [AGENTS.md](AGENTS.md): it explains how Snowy is built, how to find what is wrong, and where to adapt it.

## Contributing

Bug reports from desktops other than Cinnamon are the most useful thing you can send. For code, [AGENTS.md](AGENTS.md) is the tour for people too. `cargo test --profile quick` runs the tests.

[MIT licence](LICENSE). Built on [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), NVIDIA Parakeet, [Silero VAD](https://github.com/snakers4/silero-vad) and [scrcpy](https://github.com/Genymobile/scrcpy); see [THIRD_PARTY.md](THIRD_PARTY.md). Snowy is an independent project.
