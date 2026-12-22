# Calling Snowy from another device

A remote access app can open Snowy with its own microphone, for example a phone's. It runs one command for each call:

```
snowy remote        sound goes to its input, what happens comes from its output
```

- The computer's usual microphone is never opened during a call.
- A call is shown in light mode, with "Listening to your phone…". The shortcut at the computer takes over and ends the call.
- One call at a time: a new one replaces the old. A call is refused while the screen is locked.
- Permission to see the screen is asked in each call. Permission for mouse and keyboard lasts for the call and 5 minutes more.
- Approval cards are answered on the computer's screen, so the app should show it. Taps in the first 0.7 seconds are ignored, and no
  answer in 3 minutes means no.

## The interface

### Input: sound
Raw samples: **48 kHz, one channel, signed 16-bit little-endian**, no header, at the speed they are recorded. Blocks may have any size. Sound sent while Snowy is not listening is thrown away. Closing the
input hangs up.

### Output: one JSON object a line
Ignore fields and lines you do not know.

| Line | Meaning |
|---|---|
| `{"snowy":1}` | First line, version of this interface |
| `{"mic":true}` | Snowy listens from now on: send sound |
| `{"mic":false}` | Snowy has stopped listening: **release the phone's microphone** |
| `{"state":…}` | How things stand, complete each time, sent when something changes |
| `{"end":"…","why":"…"}` | Last line. The command then exits |

`mic` normally stays on for the whole call: Snowy listens, also while it works, until the call is ended. It can still go off and on
again, for example when someone types at the computer, so follow it.

The `state` line:

```json
{"state":"working","listening":true,"heard":"","step":"Pressing ctrl+Tab","reply":"","failed":false,"waiting":0,"ask":null}
```

| Field | Meaning |
|---|---|
| `state` | `listening` (prompt is open), `working`, `asking` (waits for an approval), `reply` |
| `listening` | The microphone is wanted. Can be true while `working` |
| `heard` | Words so far. Replace the earlier text, do not append |
| `step` | What it is doing |
| `reply`, `failed` | The answer, and whether it is an error. Emptied once there was time to read it: keep it on the phone for as long as you like |
| `waiting` | Things said during the task which have not reached it yet |
| `ask` | `{"title","detail","reason"}` of the approval card on the computer's screen |

How it ends:

| `end` | Cause | Exit code |
|---|---|---|
| `done` | Closed: by "close Snowy", the button when nothing was said, or at the computer. It no longer closes by itself | 0 |
| `local` | Snowy was opened at the computer | 0 |
| `replaced` | Another call was started | 0 |
| `locked` | The computer is locked | 1 |
| `failed` | `why` says what went wrong, in words that can be shown to the user | 1 |

If the caller hangs up there is no `end` line, and the exit code is 0. A request already running is finished, and its reply shown on the
computer. To stop it as well, run `snowy stop`.

### Commands during a call

| Command | Effect |
|---|---|
| `snowy remote press` | Something was said: sends it now instead of after a pause. Nothing was said: closes. Not listening: listens again. Exit code 1 if there is no call |
| `snowy stop` | Stops what Snowy is doing |

### An example

```
{"snowy":1}
{"mic":true}
{"state":"listening","listening":true,"heard":"", …}
{"state":"listening","heard":"Press Ctrl tab.", …}
{"state":"working","step":"Thinking", …}
{"state":"asking","ask":{"title":"Let Snowy use your mouse and keyboard?", …}, …}
{"state":"working","step":"Pressing ctrl+Tab", …}
{"state":"reply","reply":"I pressed Ctrl+Tab.", …}
{"mic":false}
{"end":"done","why":""}
```
