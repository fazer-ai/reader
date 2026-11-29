# fazer.ai voice (hosted)

The app reads through the fazer.ai gateway (`fazer-ai/reader-gateway`, `docs/reader.md` there) when the person signs in with a fazer.ai account and picks **fazer.ai voice** in Settings, Models. Everything lives in `src-tauri/src/hosted/` (account, gateway calls, sign-in), `src-tauri/src/model_families/fazer_hosted.rs` (the engine), `src-tauri/src/commands/hosted.rs` (the screen's commands) and `src/components/settings/models/HostedVoiceSettings.tsx` (the screen).

## Signing in

PKCE with a loopback redirect (RFC 8252), the flow the gateway implements:

1. The app listens on `http://127.0.0.1:<free port>/callback`, makes a verifier (32 random bytes, base64url) and its S256 challenge, and a state.
2. It opens the browser on `<origin>/connect/reader?redirect_uri=...&code_challenge=...&code_challenge_method=S256&state=...&device_name=<hostname>`. The person signs in there, on the gateway's own page, and confirms.
3. The browser comes back to the listener with `code` and `state`. Only a request to `/callback` with this sign-in's state counts: anything else gets a 404 and the wait goes on (a page that guesses the port cannot inject a code). `error=access_denied` ends the sign-in as refused.
4. The app posts the code, the verifier and the same redirect to `POST /api/v1/auth/token` and gets a refresh token (one per device) and a first access token (15 minutes). The browser's request is held open until then, so its page says whether the account got connected or not.
5. The session is written only if this sign-in is still the one waiting (checked again under the file lock): a cancel, a sign-out or a newer sign-in during the exchange wins, and the refresh token the gateway issued is revoked and deleted.

Why this flow and not the others:

- **No password in the app.** The person signs in on the gateway's page in their own browser, with whatever that page offers (password manager, social login, 2FA). The app never sees a password.
- **No deep link.** A custom URL scheme (`fazer-ai-reader://`) needs registering with each operating system, differs on Linux by desktop environment and package format, and any other app can register the same scheme and receive the code. A loopback listener needs nothing installed, and PKCE ties the code to the app that asked for it.
- **Not the device code flow.** The gateway does not implement it, and it would add a code to type for no gain on a desktop with a browser.

The sign-in waits up to 10 minutes (the code's lifetime on the gateway). **Cancel** on the screen, or a new sign-in, stops it. Once the code is exchanged, the app's window comes to the front.

## Tokens

- **Refresh token:** in the system credential store (macOS Keychain, Windows Credential Manager, Secret Service), under the service `ai.fazer.reader` and an account `fazer_ai_voice_refresh_token:<origin hash>:<nonce>`, one per sign-in. It is written to the store before `account.json` names it, so a failed sign-in leaves the previous session as it was. Old ones are deleted after a new sign-in or a sign-out, and retried when the store refuses.
- **Access token:** only in memory, renewed a minute before it expires. A route that answers 401 gets one renewal and one retry, with a token of the same session (a session that changed meanwhile is never lent to the retry). Refused again, the session is marked expired. A refresh answered `invalid_grant` (device revoked, password changed, unused past the gateway's limit) marks the session **expired**: the refresh token stays in the credential store until a sign-out revokes and deletes it or a new sign-in queues it for deletion, the voice stays selected, reads fail with "sign in again", and the screen shows **Sign in again**.
- **`account.json`** (in `<app data>/models/fazer-ai-voice/`, mode 0600 on Unix): the gateway origin of the session, the device id, the credential store account, whether it expired, and the voice chosen. Never a token.

A session belongs to the gateway origin that issued it: an app pointed at another gateway treats itself as signed out and never sends that token there.

## Signing out

`sign_out_hosted` first forgets the session locally under the same protocol as removing the remote server (the active read stops, the engine is dropped, the selection moves to a local voice), with no network and no credential store inside it. The same write moves the session to a pending revocation in `account.json`. Then it revokes the device at `POST /api/v1/auth/revoke`, only at the gateway that issued the token, and deletes the refresh token. A sign-out cut short by a quit is finished by the next sign-out or sign-in against the same gateway (a development build pointed elsewhere leaves it pending). Offline, the revocation fails quietly and the token is still deleted here. The chosen voice is kept for the next sign-in.

## Reading

`HostedEngine` wraps the OpenAI-compatible engine (`openai_compatible.rs`) with `<origin>/api/v1` as its base URL, `pcm` at 24 kHz, the model the gateway lists in `GET /api/v1/models` (asked once per run) and the chosen voice (or the first in `GET /api/v1/voices`). Before every chunk it takes a fresh access token. That preparation (and a renewal after a 401) ends when the read stops or after 30 seconds, so a stalled renewal never holds up a stop, a switch or a sign-out. Signed out, nothing is sent. Failures the person can act on come back as `[hosted:<code>] ...`, which the toast translates (`readHostedError` in `hostedVoice.ts`):

| Gateway answer                 | Code               | What the person reads            |
| ------------------------------ | ------------------ | -------------------------------- |
| 402 `quota_exceeded`           | `quotaExceeded`    | this month's minutes are used up |
| no connection                  | `offline`          | check the internet connection    |
| 401 twice, or `invalid_grant`  | `sessionExpired`   | sign in again                    |
| 502, 503, 504, a chunk timeout | `voiceUnavailable` | use the local voice for now      |
| no session                     | `signedOut`        | sign in to use this voice        |

The app does not switch to the local voice on its own when the hosted one fails: it says why and the person picks.

Like the remote server, the hosted voice is never selected on its own (`resolve_selection` skips every engine whose `is_remote()` is true): text only leaves the computer after the person picks it.

## Balance and subscription

The screen reads `GET /api/v1/usage` and shows minutes used, minutes left, where the limit comes from (`origin`: paid plan, plan assigned by fazer.ai, or community credit), when the period renews, and the subscription's state (ending at period end, payment failed). **Subscribe** opens `POST /api/v1/billing/checkout`'s URL and **Manage subscription** `POST /api/v1/billing/portal`'s, both in the browser and only when they are https. When the window gets the focus back after either, the app calls `POST /api/v1/billing/refresh` and reads the balance again at once and after 3, 10 and 30 seconds, as the Stripe webhook can be late. A gateway without these routes (404) shows "subscriptions are not available right now".

## Development

The gateway origin is `https://reader.fazer.ai` in every release build. A debug build (`bun run tauri dev`) reads `FAZER_AI_READER_GATEWAY` instead, when it is https or plain http on a loopback host, and the screen names it ("Development gateway: ..."):

```bash
FAZER_AI_READER_GATEWAY=http://127.0.0.1:3000 bun run tauri dev
```

With the gateway's own `docker compose` and dev server, a plan assigned in its Admin and `UPSTREAM_TTS_URL` pointing at a fake or local speech server, this covers the whole flow: sign-in in the browser, balance, reads, sign-out.

## Tests

- `src-tauri/src/hosted/*.rs`: sign-in end to end against a fake gateway (PKCE checked against the challenge, the redirect, the state), cancel and timeout, a keychain that refuses, renewal and the 401 retry, the expired session, sign-in again, sign-out online and offline, a session of another gateway, every billing refusal, redirects not followed.
- `src-tauri/src/model_families/fazer_hosted.rs`: reads through a fake gateway (token, model, voice), the voice changed between reads, 402, 401 then 200, 401 twice, 503, offline, signed out.
- `tests/unit/hostedVoice.test.ts`: the balance as the screen shows it and the error tags.
- `tests/hosted-voice-ui.spec.ts`: the screen in each state, with the Tauri commands mocked.
