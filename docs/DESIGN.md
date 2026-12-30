# Design

Hold a key, talk, and the words appear at the cursor in any app. Everything runs on the user's computer.

## Goals

- Live text while talking, and an accurate final text well under a second after the key goes up.
- Works in every app: text fields, terminals, browsers, office programs, X11 programs.
- Uses a GPU when it is clearly faster and has room, and falls back to the CPU in the middle of a sentence.
- Next to nothing in memory while nobody dictates: about 30 MB, no timers. The models are there only around a
  dictation.
- A person's own names and terms come out right without training.
- Simple: one window that looks like a page of COSMIC Settings.

Not goals: voice commands, sandboxed packages (COSMIC offers the input method
protocol only to programs outside a sandbox).

## How it works

- **Two models.** Nemotron 3.5 ASR Streaming writes the live text. Parakeet TDT v3 goes over the recording
  afterwards, and its text is the one that stays. Both run through transcribe.cpp (Vulkan or CPU).
- **Pieces.** From 20 s on, a pause makes the accurate model write what there is, with the time of each word. Everything
  up to the last sentence that is followed by more words goes in, and the live text drops what is written
  (`pieces.rs`). A piece is written on a thread of its own, and the live model runs on meanwhile and afterwards: each
  model has its own buffers, and the two never run on one model. The last sentence waits, because the model ends its text with a period wherever the sound stops. A
  piece goes only into the window where the dictation began. It waits while another one has the focus, while a password
  field does, and while the shortcut is held in an app that needs typed keys. The rest goes to another window only
  when the second tap is made there, in a text field.
- **Two processes.** The service (`serve`) stays: bubble, socket, the state of a dictation. The models live in a second process
  (`listen`), which the key press starts and which is ended 30 s after the last dictation. That returns the memory and
  the threads of the graphics driver, and a crash there costs one sentence, not the service. The recorder starts before
  the models load, so nothing said meanwhile is lost; the live text appears about a second later than usual.
- **Engine.** A GPU must need less than 70% of the CPU's time in a short test; the
  result is remembered per driver, kernel and model. Its memory is freed 10 s after a dictation and filled again when
  the next one starts.
- **Live text that falls behind** on the GPU moves to the CPU only when the CPU has idle cores (`/proc/stat`, looked at
  once a second), or when the GPU fails. Otherwise it stays and leaves old sound out: the live text is a preview, and the
  accurate model hears everything.
- **Typing service.** Another program puts the text in (`vendor/cosmic-ext-typing`, started when it is not there, with
  `hand.rs` as the connection). It stays connected as the input method, because Chromium apps ask for one only when they
  get the focus. Prattle names the window it means; the service checks window, field and password field in the same
  moment as it puts the text in, or says that it did not. If it ends during a dictation, another one is started, and
  what is not in the app yet is kept for the window. Without a text field, only terminals get key presses (`target.rs`): elsewhere single letters are commands, so the text is kept for the window.
- **One slot.** COSMIC allows one input method per seat. Apps that ship the typing service share the one that runs. An
  app that does not can send its text to Prattle (`Insert`), which passes it on. While another program holds the slot, the
  window says so. No abbreviation of another app expands during a dictation or from its text.
- **The shortcut is COSMIC's.** It is an ordinary custom shortcut that runs `start`. The window edits the same file as
  COSMIC Settings and reads it again every 2 s, so either shows the other's changes. Nothing else grabs keys while idle.
- **Hold or tap.** COSMIC runs `start` on the press. The typing service then takes the keyboard, passes every key on, and says
  when one of the modifiers that were down goes up, which ends the dictation. Up within 300 ms is a tap: the keyboard is free again, and the next `start` stops
  it. COSMIC does not report when the shortcut's own key goes up, so a key without Super, Ctrl, Alt or Shift can only be
  tapped. `needs_modifier` refuses the same lone keys as COSMIC Settings.
- **After a tap**, 15 s without a voice or 60 s of quiet end it, and the bubble has a cancel button. The text goes to the
  window that has the focus at the second tap.
- **Ready.** A sleeping microphone can send exact silence for half a second. `Hearing` marks the first real sound: the
  start tone plays then, and the bubble stops saying "Starting…". A microphone silent for a whole second counts as ready.
- **Bubble.** A layer surface at the bottom of the screen: a level meter, and the live text for apps that do not draw it
  (COSMIC's own apps, windows without text input).
- **Words.** A word that sounds like a listed one is spelled as listed. Ordinary words change only when another listed
  word is in the sentence. eSpeak NG says how words sound.

## Privacy

Sound is never written to disk. Text is kept only in memory (the last one, for the window). The system log gets problems; times and
lengths only when debugging. The only network access is the model download, which the user starts.
