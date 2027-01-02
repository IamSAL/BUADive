# Using BUA Dive from a phone

One web interface, served by the Mac or Windows app and shown by a phone browser, a home screen web app, or the thin Android app in `android/`. Over Tailscale the same page can also use the user's other computers, see [Several computers](#several-computers).

Where this says Mac, it means a PC as well. What is different there is in [On a Windows PC](#on-a-windows-pc).

## Listeners

| Mode | Address | Encryption | Who gets past the listener |
|---|---|---|---|
| Tailscale (default) | `127.0.0.1:8788`, published by `tailscale serve --bg --https=8443` | Tailscale's certificate | Requests whose `Tailscale-User-Login` is this Mac's own login |
| Same Wi-Fi | port 8789 on the Mac's address in that network, only while `phone_mode` is `wifi` and the Mac is on the network the user agreed to | Dive's own certificate | Anyone on the network, so everything except pairing needs a paired phone |

Exactly one mode is active. Dive removes its own `tailscale serve` entry when Tailscale mode is switched off or another program holds the port. Nothing listens while `phone_page` is off.

On Windows:

- Dive takes its ports with `SO_EXCLUSIVEADDRUSE`, so no other program can share them.
- "The network" is the router's address and hardware address on the default route of a real Ethernet or Wi-Fi adapter. A PC whose cable or Wi-Fi goes through a Hyper-V external switch or a network bridge has only virtual adapters there, so same Wi-Fi mode finds no network; Tailscale mode works.
- Tailscale mode listens on 127.0.0.1 only and needs nothing from Windows Firewall. In same Wi-Fi mode Windows asks once whether Dive may be reached, when it first listens. Allowing it needs an administrator. Cancel, or any answer of another user, makes a rule that blocks Dive, and Windows never asks again. Dive doesn't change the firewall. It looks at the rules, and when they surely block it the Phone tab says how to allow it.

## Who may do what

- Public: `GET /`, `/assets/*`, `/manifest.webmanifest`, `/sw.js`, `POST /api/pair`, `GET /api/pair/{id}`, and over Tailscale `GET /api/hello`.
- Everything else needs the `dive` cookie of a paired phone: `401 {"error","reason":"unpaired"}` otherwise. A phone removed on the Mac gets `"reason":"removed"`.
- Every `POST` needs the header `X-Dive: 1`. A request whose `Origin` isn't this computer's own page is refused, except as described under [Several computers](#several-computers), and every WebSocket needs an `Origin`. `Host` must be a name this listener is known by.
- The cookie is `HttpOnly; Secure; SameSite=Strict; Path=/`, lasts a year, and only its SHA-256 is stored, in `phones.json` (mode 0600; on Windows only this user, administrators and the system may open it) next to `config.json`.
- Removing a phone closes its open WebSockets within two seconds and drops what it still had waiting. Switching `phone_page` off drops what any phone had waiting. A task that runs goes on.
- Errors are `{"error": "plain sentence for the user"}` with a fitting status.

## Pairing

1. The Mac shows a QR code of `{base}/#pair={code}`. A code works once, for five minutes.
2. `POST /api/pair {"code","name"}` answers `200 {"id","number","state":"waiting"}` or `410 {"reason":"expired"}`. `number` is two digits. The Mac shows the same number with Allow and Don't allow for two minutes.
3. The phone polls `GET /api/pair/{id}` every second: `{"state":"waiting"|"allowed"|"denied"|"expired"}`. `allowed` is answered once and sets the cookie.
4. `POST /api/handoff` (paired) answers `{"url":"buadive://open?base=…&code=…&pin=…"}` for moving the connection into the Android app. Its code lasts ten minutes and `POST /api/pair` answers it with `"state":"allowed"` at once. It adds a second cookie to the same phone, so removing that phone ends both, and it answers without `id` or `number`. `pin` is the lowercase hex SHA-256 of the certificate in Wi-Fi mode, absent otherwise. The certificate is made once per address.

Wrong codes are rate limited with 429. Codes and tokens come from the system's random generator and are never logged.

## HTTP

| Request | Body | Answer |
|---|---|---|
| `GET /api/state` | | `State` |
| `GET /api/screen.jpg?max=…` | | JPEG, or 503 with a reason. `max` is the longest side in pixels, as today without it and never more than the display has. The Mac takes a picture only when asked, so a phone that hides the screen costs nothing |
| `POST /api/text` | `{"id","text"}` | `{"state":"running"\|"waiting"}`, 423 while the Mac is locked, 413 over 64 KB, 429 with 50 messages waiting |
| `POST /api/voice?id=…` | 16 kHz mono i16 little-endian PCM, at most two minutes | `202 {"state":"hearing"}` as soon as the sound has arrived, 423, 429. While a task runs on a locked Mac it is taken all the same, because it may be a Stop; anything else in it then fails with a reason |
| `POST /api/queue` | `{"id","do":"now"\|"remove"}` | `{}`, 409 when it is no longer waiting |
| `POST /api/stop` | | `{"removed":n}`; ends the task and drops everything waiting |
| `POST /api/new` | | `{}`; messages sent from now on belong to a fresh thread, those already waiting to the old one |
| `GET /api/hello` | | `{"dive":true,"name","os":"mac"\|"windows"\|"linux","app":{version,build}}`. Over Tailscale without a cookie, on Wi-Fi for paired phones only |
| `GET /api/computers` | | `{"computers":[{"base","name","os"}]}`, the user's other computers that run Dive, by name. One whose Dive is from before [several computers](#several-computers) has `"old":true`, its Tailscale name and no `os`. Empty on Wi-Fi |
| `GET /api/threads` | | `{"threads":[{"id","title","count","at","open","running"}]}` newest first |
| `GET /api/threads/{id}` | | `Thread` |
| `POST /api/approval` | `{"id","allow"}` | `{}`, 409 when it was already answered |
| `GET /api/saved`, `POST /api/saved` | `{"items":["…"]}` | `{"items":["…"]}`; at most 100, each at most 500 characters |
| `GET /api/words` | | `{words: [{word, heard: [string], learned}], suggestions: [{heard: string\|null, word: string\|null}]}`, the user's own words |
| `POST /api/words` | `{"do":"add"\|"remove"\|"skip","word","heard"}` | the same as `GET`, 409 with a reason when it couldn't be saved |
| `GET /api/clipboard` | | `{"text"}`, 404 when the Mac has no copied text, 413 over 1 MB |
| `POST /api/clipboard` | `{"text"}` | puts it on the Mac's clipboard and presses ⌘V, or Ctrl+V on Windows; 423 while locked, on Windows 503 when the program in front has more rights than Dive |
| `GET /api/models` | | `{"models":[{"id","label","about","mb","installed","active"}]}` |
| `POST /api/model` | `{"id"}` | switches, or starts a download on the Mac and switches when it is done |
| `POST /api/model/cancel` | | `{}` |
| `POST /api/lock` | | `{}`; locks the Mac's screen |
| `GET /api/phone` | | `{"name","mode":"tailscale"\|"wifi","mac","pin"}` |
| `POST /api/disconnect` | | removes the asking phone |
| `POST /api/app` | | `{"url":"/app.apk?key=…"}`; for ten minutes that address needs no cookie, so the Android app can leave its own update to the phone's browser |
| `GET /app.apk` | | the Android app, 404 when this build has none |

`id` in `text` and `voice` is made by the phone. Repeating an `id` never runs or queues it twice, so a retry after a lost connection is safe.

### Messages wait their turn

A phone never waits for Dive. Each message is taken at once, sound is written down in the background, and everything keeps the order it was sent in. Then it is the same as talking or typing at the Mac: a running task gets it immediately, word for word, and without one it starts a task. What it does to a running task is up to the harness, so "After that, ..." waits for its end and a request of its own may set it aside. The sentences of one Live are utterances of one voice session.

A message waits only for an open approval (it is never an answer to one), a locked Mac, a task that is being stopped, and a fresh conversation after New. `do: "now"` hands a waiting one to the running task anyway. A message that only means Stop, or only gives up the task as "Never mind" does, acts as soon as it is understood: it ends the task and drops what was sent before it. Messages older than 15 minutes when the Mac is unlocked fail with a reason instead of running.

```
State {
  system: "mac"|"windows",               // missing means mac
  running: bool, activity: "Ready"|"Starting"|"Reading"|"Thinking"|"Acting"|"Watching"|"Verifying"|"Waiting",
  detail: string|null, thread: Thread,
  locked: bool,                            // on Windows also while a question for permission (UAC) covers the screen
  unlockable: bool,                        // a locked PC whose lock screen `/api/control` can show, see below
  queue: [{id, you: string|null, state: "hearing"|"waiting"|"failed", reason: "silence"|"stopped"|string|null}],  // oldest first
  control: bool,                           // this phone may use the mouse and keyboard
  approval: {id, action, target, detail}|null,
  speech: {id, label, claude: bool, download: {id, percent}|null, error: {id, message}|null},
  monitors: [{id, main, x, y, w, h}],      // points, on Windows pixels, same space as the live screen
  screen_sharing: bool, android_app: bool, version: string,
  app: { version, build },                       // of the Mac app
  android_version: { version, build } | null     // of the Android app it carries
}
Thread { id: string|null, turns: [{id, you, dive: string|null, ok: bool|null, at: unix_ms}] }
```

## WebSockets

- `/api/events`: the server sends `State` as JSON on connect and whenever it changes, at most four times a second, and `{"ping":n}` every 20 seconds. The phone sends nothing. `/api/events?watch` sends the same, but doesn't count as a connected phone for [staying unlocked](#staying-unlocked).
- `/api/vnc`: binary frames, bytes to and from this Mac's Screen Sharing on `127.0.0.1:5900`; closes with 4001 when Screen Sharing is off. Used to sign in the first time and while the Mac is locked. noVNC signs in with a name and password this Mac accepts for Screen Sharing, which Dive neither keeps nor logs. They pass encrypted, so Dive can't tell which account of this Mac it was: any that may use Screen Sharing lets an already paired phone control the session Dive runs in. Dive only watches the reply: when Screen Sharing accepts the sign-in, the phone is remembered as allowed to control (`control` in `phones.json`, cleared when the phone is removed). On Windows it always closes with 4001, see below.
- `/api/control`: Dive's own fast picture and input, for a phone with `control`. Closes with 4003 without it, also at the moment it is taken away, 4004 while the Mac is locked, 4005 without Screen Recording permission or when someone stopped the recording from the menu bar, 4006 without Accessibility permission, 4002 when a newer session of the same phone took over, and 1011 when the screen could not be captured. On Windows its reason is a sentence for the user, and the phone doesn't try again by itself.

### `/api/control`

From the Mac, text frames are JSON and binary frames are pictures.

- `{"t":"video","codec":"avc1.…","w","h","monitor":id,"x","y","pw","ph"}` before the first picture and whenever the size, monitor or encoder changes. `w`,`h` are pixels in the video, `x`,`y`,`pw`,`ph` the shown part of the desktop in points.
- `{"t":"cursor","x","y"}` in points, when the Mac's cursor moved for another reason than this phone. The cursor is never in the picture.
- `{"t":"refused"}`, only from Windows, when a program with more rights than Dive came to the front, such as Task Manager or another one that runs as administrator. Windows drops every click and key for it without a word, and the phone says so.
- Binary: `u8` with 1 for a key frame and 2 for the same picture again, `u32` big-endian number, `u64` big-endian capture time in microseconds, then H.264 in Annex B with SPS and PPS before each key frame. No B-frames.

From the phone, JSON:

- `{"t":"show","monitor":id|"all","max":pixels}` first, and to change monitor. `max` is the longest side worth sending. `{"t":"key frame"}` after a decoder error. `{"t":"rest"}` and `{"t":"go"}` while hidden.
- `{"t":"got","n":number}` for each picture that arrived and `{"t":"ack","n":number}` for each one shown. The Mac keeps few pictures on the way, drops old ones instead of queueing, and lowers the bitrate when `got` falls behind. Many phones keep the newest pictures until more arrive, so after a change the Mac sends the same picture again, up to 24 times, until the changed one was shown. It waits when a phone falls further behind than it always is.
- `{"t":"move","x","y"}`, `{"t":"down"|"up","b":"left"|"right","x","y","clicks":1|2|3}`, `{"t":"scroll","dx","dy"}` in points; positive moves the content right and down, as under a finger. A move with a button down drags.
- `{"t":"key","k":name,"down":bool}` with the names on the key rows (`"⌘"`, `"⌥"`, `"⌃"`, `"⇧"`, `"Esc"`, `"Tab"`, `"Space"`, `"Return"`, `"←"`, `"F5"`, …) or one character for its key on a US layout; `{"t":"text","s"}` types any text.
- Everything held is let go when the socket closes, rests, or is silent for five seconds. A phone that connects again presses the keys it still holds once more.
- While an approval is open on the Mac, Return and text with a line break do nothing, because Return would answer it. Neither does a mouse button in its first one and a half seconds. The phone answers with `POST /api/approval`.

- `/api/live`: a phone's talk while it goes on, described below. Closes with 4004 while the Mac is locked, 4002 when a newer session of the same phone took over, and 1008 for anything but this format or for more sound than two minutes plus the time since it opened.

### `/api/live`

Live talk is cut into sentences, and each one becomes an ordinary voice message with its own `id`: Stop, Remove and failures work the same, but it doesn't wait for a running task, see [Messages wait their turn](#messages-wait-their-turn). The phone keeps every sentence until the Mac has it, so losing this socket loses nothing: the phone then finds the pauses itself and sends each sentence with `POST /api/voice`.

- From the phone, binary: `u32` big-endian number of the first sample since the socket opened, then 16 kHz mono i16 little-endian PCM, about ten times a second.
- From the phone, JSON: `{"t":"take","id","from","to"}` makes the samples from `from` up to `to` a voice message. It is answered with `{"t":"taken","id"}`, or `{"t":"refused","id","status","error"}` as `POST /api/voice` would, or with status 410 when the Mac no longer has all of that sound, so the phone sends its own. Quiet before the first word is left out. `id` works across both ways of sending, so a retry is safe. Messages the phone still had to send from before go first.
- From the Mac, JSON: `{"t":"pause","at":sample}` when a sentence seems finished, `{"t":"words","from":sample,"text"}` with what was understood since `from`, replacing earlier words for it. Words are a preview: they give way to real messages and to the Mac's own microphone, may come late or not at all, and are never run.
- A sentence ends after 0.5 s of quiet when its words sound finished, after 1.1 s when they can't be the end ("and", "the", "…"), and after 0.8 s when the Mac can't tell. It also ends at a gap of 0.2 s or more once the speech model hears another sentence after it, so `pause` may come while the next one is being said.
- The Mac keeps at most the last two minutes of sound, forgets what was taken, and stores nothing.

`/api/live?held` is for a recording that is sent as one, when the talk button is let go or tapped again. The sound arrives in the same way while it is said, so that nothing is left to upload at the end: the phone asks with one `take` for all of it. The Mac sends no `pause` and no `words`, gives the speech model nothing before that `take`, and leaves no quiet out. A recording that is cancelled is never taken: the phone closes the socket and the Mac forgets the sound. Without this socket, or when it opened too late or answers with 410, the phone sends the recording with `POST /api/voice` as before.

### Where speech becomes words

A phone sends sound, never words it recognized itself: over `/api/live` while it is said, or as a finished recording with `POST /api/voice` when that socket is of no use. The Mac writes both down with the speech model chosen in Settings, so a phone downloads no model and its own speed doesn't matter.

Recognizing on the phone with Tiny ASR's WebAssembly build and sending only the words was measured and not kept. The same 7.5 s recording takes 56 ms on an M4 Pro with Tiny ASR (220 ms with Cohere Transcribe 2 Nano), and 166 to 218 ms in WebAssembly on one core of that same Mac, before a phone's slower processor is counted. All it would save is sending the sound, which `/api/live` has already done by the time a sentence ends or the button is let go. It would also cost each phone a 31 MiB download and about 145 MiB of memory.

## Several computers

The page is served by one computer, its home, and talks to the others directly. Over Tailscale each is `https://<machine>.<tailnet>.ts.net:8443`. Machines of one tailnet are the same site for a browser, because `ts.net` is a public suffix, so each computer's own `dive` cookie works with `credentials: "include"`. The page opens from its service worker while home is off. On Wi-Fi none of this exists.

### Which pages may do what

Another computer's page has an `Origin` of `https`, port 8443 and one name in this computer's own tailnet. Any other foreign `Origin` gets 403 without CORS headers, and so does every foreign one on Wi-Fi.

- From the same tailnet, a page may read `GET /api/hello`, `POST /api/pair`, and `GET /api/pair/{id}` for a question it asked itself. Any other page is told `expired`.
- For all other `/api/*` and every WebSocket, the cookie's phone must have that origin in `homes` in `phones.json`. Otherwise the answer is `403 {"reason":"unpaired"}`, or 401 without a valid cookie. `/`, `/assets/*` and the other files are never given to another page.
- Every answer to such a page, also a refusal, carries `Access-Control-Allow-Origin` with that origin, `Access-Control-Allow-Credentials: true` and `Vary: Origin`. The exceptions are a wrong `Host` or Tailscale login, and a request that can't be read.
- `OPTIONS` answers 204 with the methods `GET, POST`, the headers `content-type, x-dive` and `Access-Control-Max-Age: 600` for `/api/hello` and `/api/pair`, and for everything else once some phone has the origin in `homes`. Otherwise 403, so after the last such phone was removed a page learns why only from a `GET` without `X-Dive`.
- `connect-src` of the page also allows `https://*.<tailnet>:8443` and `wss://*.<tailnet>:8443`, over Tailscale only.

### Finding and adding one

`GET /api/computers` asks Tailscale for the online machines of this computer's own login, without those shared in from others, and asks each for `/api/hello`, all at once and for at most three seconds. It follows no redirects. An older Dive refuses that question with `"reason":"unpaired"`, which shows that it needs an update. The page itself can't tell such a computer from one that is off, because its browser hides both answers.

`POST /api/pair {"ask":true,"name"}` needs no code, but the `Origin` of another computer in the tailnet. Tailscale must say that it belongs to this computer's own user, also for a pair with a code. Otherwise the answer is 403, or 503 when Tailscale doesn't say. It answers as with a code, and the computer opens its window on the question, which also names the computer whose page asks. Only while no other question waits: otherwise `409 {"reason":"busy"}`. After five such questions in ten minutes the answer is 429. A page of another computer may also pair with a code, or with one from `/api/handoff`.

Whoever is let in from another computer's page gets that origin in `homes`. When the request carried the cookie of a phone that is paired here already, that phone gets the origin and one more cookie instead of a second entry. Removing a phone ends its access to this computer only.

### What the page keeps

- `dive.computers` in `localStorage`: `[{base,name,mac,os,pic,seen,notify}]` in the user's order. `mac` is the computer's own name, `name` what the user calls it, `notify` is only `false` when it was switched off. Home is an entry like the others, with `base` equal to `location.origin`, and is added by itself when the phone is paired there. `pic` is a small JPEG data URL of the last picture shown, never fetched just for the list. `dive.at` is the `base` used last, which opens first.
- The computer in use has every connection described above. Each other one has one `/api/events?watch` while the page is visible, for its status and for the amber number of computers that wait for an approval.
- A message waiting to be sent is stored with the `base` it was made for and is only sent there. Those stored before belong to home.
- `#at=<encoded base>` opens that computer, if it is in the list.
- Removing one sends it `POST /api/disconnect` and drops it from the list. One that answers 401 stays in the list with a way to add it again or remove it, and changes nothing for the others. One that doesn't answer is offline, whether it sleeps or Dive has quit there.
- A question to another computer is kept in `sessionStorage` for its two minutes, so its number is still there after a reload.

## Bridge offered by the Android app

`window.DiveApp`, absent elsewhere: `version()`, `build()`, `notifications()` → `"on"|"off"|"blocked"`, `askNotifications()`, `background()` → bool, `askBackground()`, `openSettings()`, `setAlerts(approvals: bool, finished: bool)`, `alerts()` → JSON `{"approvals","finished"}`, `keepAwake(on: bool)`, `scan()`, `forget()`, and three that replace browser features a WebView lacks: `clipboard()` → the phone's copied text, `speak(text, language)` with a two-letter language, using only voices stored on the phone, `stopSpeaking()`. After any permission question the app calls `window.diveAppChanged?.()`. After `speak` has read everything, or can't, it calls `window.diveAppSpoke?.(ok: bool)`; `stopSpeaking()` and a newer `speak` end it without that call. Every method throws unless the paired Mac's page is loaded, so also after `forget()`.

With several computers there are two more, which the page checks for before using them:

- `computers(json)` takes `[{"base","name","notify":bool,"current":bool}]` whenever the list, a name, `notify` or the current computer changes. The app keeps only addresses on port 8443 in home's own tailnet, lets the page reach those, and holds one connection for each with a cookie and `notify`: `/api/events` for the current one, `/api/events?watch` for the others. A notification names its computer, its Allow and Deny go there, and a tap opens `{home}/#at=<encoded base>`. A refusal or silence from one ends only its own connection.
- `window.diveAppLink?.({base, code})`, called by the app when a code of another computer in the same tailnet was scanned or opened. The page pairs there with the code. Without that function, or for any other address, the app asks whether to replace the connection as before.

## Staying unlocked

With "Stay unlocked while a phone is connected" on, a Mac with an open connection from a paired phone (`/api/events?watch` doesn't count), or one that ended less than five minutes ago, keeps its display on and ignores a closed lid. Closing the lid otherwise puts the Mac to sleep, which locks it and then drops the phone. On battery the closed lid only counts when the user chose "Always", and below 20% nothing is held. Locking the Mac by hand still works.

Only root may turn off sleeping with a closed lid. The switch asks for the administrator password once and adds `/etc/sudoers.d/buadive-lid`, which allows `pmset disablesleep 0` and `1` and nothing else. Delete that file to take the permission back. A shell outside Dive turns sleeping on again when Dive quits or crashes, and Dive does so at its next start after a power loss.

## On a Windows PC

The interface is the same, and `State.system` is `"windows"`. The page is served with `<html data-system="windows">`, so it says PC before the first `State`. It offers Windows keys and never signs in, unlocks or opens `/api/vnc`: 4003 and 4004 on `/api/control` end in a sentence that says what to do at the PC.

### Who may control

- Windows has no Screen Sharing to sign in to. Each phone has a switch, Control, in Dive on the PC, under Settings, Phone. It is off until the user turns it on, and a phone that was removed and connected again starts with it off.
- It is `control` in `phones.json` and in `State`. Nothing a phone can send changes it. It can't be turned on while Dive works on a task, because any phone can give Dive one, and the task could click the switch. Turning it off takes effect at once: a running `/api/control` lets go of every key and button and closes with 4003. If that can't be saved, `phones.json` is deleted, so every phone has to connect again after Dive restarts. Windows refuses both while another program reads the file, so Dive tries again every second until one of them worked. Removing a phone works the same way.
- As on the Mac, giving Dive tasks, looking at still pictures, pasting and Lock only need a paired phone, not Control.
- `/api/vnc` closes with 4001 at once. Dive never connects to port 5900 there, because a VNC server on a PC is some other program, and signing in to it means nothing. `screen_sharing` is always false.
- Windows has no permissions like Screen Recording and Accessibility, so 4006 doesn't occur.

### Approvals

Dive's question is a card of its own on the PC, and the phone answers it with `POST /api/approval` as on the Mac. While it is open, the key Y is held back too, because it would allow the action. A mouse button that went down before the card opened doesn't press it when it comes up there.

### Screen and input

- Positions and sizes are pixels of all displays together, not points. The main display starts at 0, 0.
- `"⌘"` is the Windows key, `"⌥"` is Alt and `"⌃"` is Ctrl. `POST /api/clipboard` presses Ctrl+V.
- A held key whose release Windows refuses, because the screen was locked or a program with more rights came to the front, is let go as soon as Windows takes it.
- The picture needs Windows' own video parts. An N edition of Windows only has them with Microsoft's Media Feature Pack. It also needs a monitor that is connected and switched on. The phone says so when one of them is missing.

### Staying reachable

- While `phone_page` and `keep_awake` are on, Dive asks Windows not to sleep, except on battery at 20% or less. The display may turn off. Closing the lid or choosing Sleep still puts the PC to sleep, and a PC on battery may fall asleep all the same.
- Windows may offer to open Dive again after a crash, if Dive starts with Windows. There is no daily wake.

### What a phone can't do

- Unlock the PC without the [lock screen helper](#the-lock-screen-of-a-pc). While it is locked, `/api/control` then closes with 4004, and messages wait as they do on the Mac.
- Sign in after a restart, because Dive only starts once its user has signed in.
- Answer Windows' own question for an administrator's permission (UAC). Windows shows it where no ordinary program can see or click. Until someone answers it at the PC, the PC counts as locked.
- Click or type in windows of programs that run as administrator, such as Task Manager. They are in the picture, but Windows drops the input. Dive notices such a program in front and sends `refused`. Dive itself doesn't run as administrator.
- Send Ctrl+Alt+Delete or Windows+L, which Windows takes from a real keyboard only. `POST /api/lock` locks the PC.

Claude Code's dictation and Voice Isolation exist on the Mac only.

### The lock screen of a PC

Windows shows its lock screen on a desktop of its own, where only programs of Windows itself can see or click. "Control this PC while it's locked" under Settings, Phone, installs a helper for that. Windows asks for an administrator's permission once. The same switch removes it, and so does uninstalling Dive.

- The service `BUADiveLockScreen1` runs a copy of Dive in `Program Files\BUA Dive Lock Screen`, where only administrators can change it. When a session is locked, it starts that copy as SYSTEM on the lock screen. The copy ends when the session is unlocked.
- Dive talks to it over a named pipe that only the session's user can open, under a name that only administrators can take. It carries the picture and the input, nothing about phones.
- Dive decides who may use it: a phone needs Control, as for the unlocked PC. The phone's `/api/control` stays open when the PC is locked or unlocked and only gets another picture. Without the helper it closes with 4004.
- The helper does nothing while the session isn't locked. So it can't answer Windows' questions for permission (UAC): any program of the user could then allow itself everything.
- What is typed goes to Windows and is neither kept nor logged.
