# Using BUA Dive from a phone

One web interface, served by the Mac app and shown by a phone browser, a home screen web app, or the thin Android app in `android/`.

## Listeners

| Mode | Address | Encryption | Who gets past the listener |
|---|---|---|---|
| Tailscale (default) | `127.0.0.1:8788`, published by `tailscale serve --bg --https=8443` | Tailscale's certificate | Requests whose `Tailscale-User-Login` is this Mac's own login |
| Same Wi-Fi | port 8789 on the Mac's address in that network, only while `phone_mode` is `wifi` and the Mac is on the network the user agreed to | Dive's own certificate | Anyone on the network, so everything except pairing needs a paired phone |

Exactly one mode is active. Dive removes its own `tailscale serve` entry when Tailscale mode is switched off or another program holds the port. Nothing listens while `phone_page` is off.

## Who may do what

- Public: `GET /`, `/assets/*`, `/manifest.webmanifest`, `/sw.js`, `POST /api/pair`, `GET /api/pair/{id}`.
- Everything else needs the `dive` cookie of a paired phone: `401 {"error","reason":"unpaired"}` otherwise. A phone removed on the Mac gets `"reason":"removed"`.
- Every `POST` needs the header `X-Dive: 1`. Every WebSocket needs an `Origin` equal to its own `Host`. `Host` must be a name this listener is known by.
- The cookie is `HttpOnly; Secure; SameSite=Strict; Path=/`, lasts a year, and only its SHA-256 is stored, in `phones.json` (mode 0600) next to `config.json`.
- Removing a phone closes its open WebSockets within two seconds.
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
| `GET /api/screen.jpg` | | JPEG, or 503 with a reason |
| `POST /api/text` | `{"id","text"}` | `{"heard"}`, 423 while the Mac is locked, 413 over 64 KB |
| `POST /api/voice?id=…` | 16 kHz mono i16 little-endian PCM, at most two minutes | `{"heard"}`, 422 `{"reason":"silence"}`, 423, 503, 409 when Stop came first |
| `POST /api/stop` | | `{}` |
| `POST /api/new` | | `{}`; the next command starts a fresh thread |
| `GET /api/threads` | | `{"threads":[{"id","title","count","at","open","running"}]}` newest first |
| `GET /api/threads/{id}` | | `Thread` |
| `POST /api/approval` | `{"id","allow"}` | `{}`, 409 when it was already answered |
| `GET /api/saved`, `POST /api/saved` | `{"items":["…"]}` | `{"items":["…"]}`; at most 100, each at most 500 characters |
| `GET /api/clipboard` | | `{"text"}`, 404 when the Mac has no copied text, 413 over 1 MB |
| `POST /api/clipboard` | `{"text"}` | puts it on the Mac's clipboard and presses ⌘V; 423 while locked |
| `GET /api/models` | | `{"models":[{"id","label","about","mb","installed","active"}]}` |
| `POST /api/model` | `{"id"}` | switches, or starts a download on the Mac and switches when it is done |
| `POST /api/model/cancel` | | `{}` |
| `POST /api/lock` | | `{}`; locks the Mac's screen |
| `GET /api/phone` | | `{"name","mode":"tailscale"\|"wifi","mac","pin"}` |
| `POST /api/disconnect` | | removes the asking phone |
| `GET /app.apk` | | the Android app, 404 when this build has none |

`id` in `text` and `voice` is made by the phone. Repeating an `id` returns the first answer without running the command again, so a retry after a lost connection is safe.

```
State {
  running: bool, activity: "Ready"|"Starting"|"Reading"|"Thinking"|"Acting"|"Watching"|"Verifying"|"Waiting",
  detail: string|null, locked: bool, thread: Thread, approval: {id, action, target, detail}|null,
  speech: {id, label, claude: bool, download: {id, percent}|null, error: {id, message}|null},
  monitors: [{id, main, x, y, w, h}],      // points, same space as the live screen
  screen_sharing: bool, android_app: bool, version: string
}
Thread { id: string|null, turns: [{id, you, dive: string|null, ok: bool|null, at: unix_ms}] }
```

## WebSockets

- `/api/events`: the server sends `State` as JSON on connect and whenever it changes, at most four times a second, and `{"ping":n}` every 20 seconds. The phone sends nothing.
- `/api/vnc`: closes with 4001 when Screen Sharing is off. Binary frames, bytes to and from this Mac's Screen Sharing on `127.0.0.1:5900`. noVNC signs in with the Mac's own name and password. Dive never sees them outside this pipe and never stores them.

## Bridge offered by the Android app

`window.DiveApp`, absent elsewhere: `version()`, `notifications()` → `"on"|"off"|"blocked"`, `askNotifications()`, `background()` → bool, `askBackground()`, `openSettings()`, `setAlerts(approvals: bool, finished: bool)`, `alerts()` → JSON `{"approvals","finished"}`, `keepAwake(on: bool)`, `scan()`, `forget()`, and three that replace browser features a WebView lacks: `clipboard()` → the phone's copied text, `speak(text, language)` with a two-letter language, using only voices stored on the phone, `stopSpeaking()`. After any permission question the app calls `window.diveAppChanged?.()`. After `speak` has read everything, or can't, it calls `window.diveAppSpoke?.(ok: bool)`; `stopSpeaking()` and a newer `speak` end it without that call. Every method throws unless the paired Mac's page is loaded, so also after `forget()`.
