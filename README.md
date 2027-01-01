# R-Guard

[![CI](https://github.com/Temake/R-Guard/actions/workflows/ci.yml/badge.svg)](https://github.com/Temake/R-Guard/actions/workflows/ci.yml)

A local catcher for one-time codes (OTP) sent by SMS and email, built for **bulk testing** of apps and APIs that log users in with codes.

- Creates **N fictional phone numbers and emails at once** (a *run*), one per simulated user.
- **Imitates the HTTP APIs** of common SMS/email providers and runs an **SMTP server**, so your app sends its OTPs to R-Guard instead of real phones and inboxes. No provider account, no cost, nothing leaves your machine.
- Tests (in any language) **wait for the code** over a REST API.
- Every message is **deleted 10 minutes** after it arrives. Runs are deleted after 60 minutes.
- No API key. It listens on `127.0.0.1` by default for that reason.

> Status: phase A (message catcher), phase B (`rguard run`, bulk scenario runner) and phase C (`rguard discover`, writes scenarios from your NestJS / FastAPI / Express code or OpenAPI spec).

## Run it

Prebuilt binaries for Linux, Windows and macOS are attached to each [release](https://github.com/Temake/R-Guard/releases), and to every CI run under **Artifacts** (Actions → Builds). Or build from source:

```sh
cargo run --release --bin rguard
# web UI / API / mock providers: http://127.0.0.1:7878
# SMTP:                          127.0.0.1:2525
```

Options (`rguard --help`):

| Flag | Default | Meaning |
|---|---|---|
| `--http` | `127.0.0.1:7878` | API, mock providers and web UI |
| `--smtp` | `127.0.0.1:2525` | SMTP catcher |
| `--ttl` | `10m` | Message lifetime |
| `--run-ttl` | `60m` | Run lifetime (its numbers and emails are released after this) |
| `--max-wait` | `120s` | Longest a wait request may block |
| `--max-run-size` | `10000` | Most identities per run |
| `--email-domain` | `rguard.test` | Domain of generated emails (`.test` can never deliver for real) |
| `--phone-prefix`, `--phone-digits` | US fictional | Generate `PREFIX` + counter instead, e.g. `--phone-prefix +2348000 --phone-digits 6` |

## Point your app at R-Guard (test environment only)

Your app keeps its normal provider code. In the test environment, change only the provider's base URL or host:

| Your app uses | Real base URL | Point it at |
|---|---|---|
| Twilio Messaging | `https://api.twilio.com` | `http://127.0.0.1:7878` |
| Twilio Verify | `https://verify.twilio.com` | `http://127.0.0.1:7878` |
| Vonage SMS / Messages | `https://rest.nexmo.com` / `https://api.nexmo.com` | `http://127.0.0.1:7878` |
| Termii | `https://api.ng.termii.com` | `http://127.0.0.1:7878` |
| Africa's Talking | `https://api.africastalking.com` | `http://127.0.0.1:7878` |
| AWS SNS (SMS publish) | `https://sns.<region>.amazonaws.com` | `http://127.0.0.1:7878` (SDK `endpoint` option) |
| SendGrid | `https://api.sendgrid.com` | `http://127.0.0.1:7878` |
| Resend | `https://api.resend.com` | `http://127.0.0.1:7878` |
| SMTP (Nodemailer, Django, Laravel, ...) | your mail server | host `127.0.0.1`, port `2525`, no TLS, any username/password |
| Anything else | | `POST /sms {"to","body"}` or `POST /email {"to","subject","text","html"}` |

Imitated endpoints: `POST /2010-04-01/Accounts/{sid}/Messages.json`, `POST /v2/Services/{sid}/Verifications` and `/VerificationCheck` (R-Guard generates the code and approves it like Twilio does), `POST /sms/json`, `POST /v1/messages`, `POST /api/sms/send`, `POST /version1/messaging` and `/bulk`, `POST /` with `Action=Publish`, `POST /v3/mail/send`, `POST /emails`.

Generated phone numbers are in the `555-0100`–`555-0199` block, which is reserved for fiction in every US area code. Even if your app is accidentally still connected to a real provider, no real person gets a text.

## Test API

### Create a run of N identities
```http
POST /api/runs
{"count": 500, "label": "signup-load"}
```
```json
{ "id": "r7f3a9c21d0", "count": 500, "expires_at": "...",
  "identities": [ {"index": 1, "phone": "+12015550100", "email": "u1.r7f3a9c21d0@rguard.test"}, ... ] }
```

### Wait for a code
```http
GET /api/runs/{run}/identities/{index}/otp?wait=30s&channel=sms
GET /api/inbox/{phone-or-email}/otp?wait=30s
```
```json
{ "code": "483920", "address": "+12015550100", "links": [], "waited_ms": 812, "message": { ... } }
```
- `wait`: `30`, `30s`, `500ms` (default `0`, return immediately). Times out with `404 {"error":"timeout"}`.
- `channel`: `sms` or `email`. Without it, an identity waits on both its phone and its email.
- `pattern`: your own regex, e.g. `pattern=token:%20([A-Z0-9]{6})`. The first capture group is the code.
- The **newest unread** code is returned and marked read, so after "resend code" the next call waits for the new one. Use `mark_read=false` to peek, or `include_read=true` to see read messages too.
- `/latest` instead of `/otp` returns the newest message even if it has no code, which is useful for magic links (`links` field).

### Other endpoints
| | |
|---|---|
| `GET /api/runs/{run}/report` | Per channel: identities that received a message, with an OTP, with duplicates, and the indexes still missing |
| `GET /api/runs`, `GET /api/runs/{run}`, `DELETE /api/runs/{run}` | List, inspect or release runs (an expired run answers `410`) |
| `GET /api/runs/{run}/identities/{index}` | An identity and all of its messages |
| `GET /api/inbox/{address}`, `DELETE /api/inbox/{address}` | Messages for any address, including ones not in a run |
| `GET /api/messages?limit=100&channel=sms`, `DELETE /api/messages` | Newest messages across everything, or clear them all |
| `GET /health` | Status and limits |
| `GET /` | Web UI with live messages and runs |

## Bulk runs without writing code: `rguard run`

Describe the flow once in a scenario file, and R-Guard runs it for N simulated users at once, waits for every OTP itself, and reports what passed and failed. See [`examples/signup-otp.yaml`](examples/signup-otp.yaml).

```yaml
target: http://localhost:3000
count: 1000
concurrency: 100
steps:
  - name: signup
    request: { method: POST, path: /auth/signup, json: { phone: "{{phone}}", email: "{{email}}" } }
    expect: { status: 201 }
  - wait_otp: sms
  - name: verify
    request: { method: POST, path: /auth/verify, json: { phone: "{{phone}}", code: "{{otp}}" } }
    extract: { token: json.data.token }
  - name: profile
    request: { path: /me, headers: { Authorization: "Bearer {{token}}" } }
```

```sh
rguard run signup.yaml --dry-run                 # print what user 1 would send; sends nothing
rguard run signup.yaml -n 5000 -c 200 --report report.json
```

```
R-Guard run  phone signup with SMS OTP
  target      http://127.0.0.1:3999
  run         r25a0f1040a (1000 identities, concurrency 100, codes via in-process)
  duration    10.5s (95.4 flows/s)

  PASS  1000/1000 flows passed (100.0%), 0 failed

  #   step                                    ok  failed skipped      p50      p95      p99      max
  1   signup                                1000       0       0    242ms   4070ms   4309ms   4506ms
  2   wait_otp (sms)                        1000       0       0      0ms      0ms      0ms      0ms
  3   verify                                1000       0       0    226ms    303ms    352ms    791ms
  4   profile                               1000       0       0    167ms    185ms    188ms    193ms

  OTP delivery (request sent -> message caught): p50 238ms  p95 4046ms  p99 4307ms  max 4503ms
```

When flows fail, they are grouped by step and reason, with sample identities and an excerpt of the response:

```
  FAIL  0/50 flows passed (0.0%), 50 failed
  ...
  Failures
      50 x  step 2 wait_otp (email): no OTP received within 1s
            identities 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, ...
            e.g. sent to u1.r8e5160dc5f@rguard.test
```

**Steps:** `request` (method, `path` or `url`, `query`, `headers`, and one of `json`/`form`/`body`), `wait_otp` (`sms`, `email`, or `{ channel, timeout, as, pattern }`), `wait_message` (for magic links: `{ channel, link_contains, as }`, stores `{{link}}`), and `sleep`.

**Checks:** by default a request must return 2xx. `expect` can set `status` (one or a list), `body_contains`, and `json: { path: value }`.

**Variables:** `{{phone}}`, `{{phone_digits}}`, `{{email}}`, `{{index}}`, `{{run_id}}`, `{{uuid}}`, `{{timestamp}}`, `{{random_digits}}`, `{{env.NAME}}`, your own `vars`, the code from `wait_otp` (`{{otp}}`), and anything you `extract` (`status`, `body`, `json.<path>`, `header.<name>`, `cookie.<name>`, `regex:<pattern>`). Cookies are kept per simulated user automatically. The whole file is checked before anything is sent, including variables used before they are defined.

**Which R-Guard catches the codes:** an R-Guard already answering on `--http` (default `127.0.0.1:7878`) is used; otherwise `rguard run` starts one itself. Use `--server URL` for one running elsewhere (e.g. in Docker).

**Safety:** the target must be localhost or a private network (`10.*`, `192.168.*`, `*.local`, `*.test`, ...). For your own staging server, pass `--allow-host staging.myapp.com`.

**Protecting the machine it runs on.** Bulk runs usually share one computer with your app and its database, so R-Guard looks after it:

| | Default | Change it |
|---|---|---|
| **Holds back new flows when the machine is overloaded:** CPU at or above 90% (3-second average) or free memory below 512 MB / 5% of RAM. Flows already running continue; new ones wait until it recovers. If that lasts 60 s, the run stops and says why | on | `guard: { max_cpu: 80, min_free_memory_mb: 1024, max_pause: 2m }`, or `--no-guard` |
| **Request rate limit** across all flows | none | `rate: 50` (requests/second) or `--rate 50` |
| **Gradual start:** reaches full concurrency over 1 s per 50 flows (max 30 s) | on above 50 concurrent | `ramp_up: 10s`, or `ramp_up: 0` |
| **Stops when the app looks down:** after N flows in a row fail | 50 | `stop_after_failures: 20`, `--stop-after-failures 0` to never stop |
| **Asks before very high concurrency** (above 500); non-interactive or `--quiet` runs need `--yes` | on | `--yes` |
| **Runs below normal priority** so your desktop, editor and app stay responsive | on | `--normal-priority` |
| **Flat memory:** results are folded into totals as flows finish; with `--report report.json`, every flow is streamed to `report.flows.jsonl` instead of kept in memory | always | |

The report also says how busy the machine was (CPU average and peak, lowest free memory, R-Guard's own memory, how long new flows were held back), and warns when the CPU was saturated for most of the run, because then slow timings may come from the machine rather than your app. Measured on a 4-thread laptop: 2,000 users at concurrency 200 used **38 MB** in R-Guard; the CPU, shared with the app, was the limit. For heavier load, run R-Guard in Docker with `--cpus`/`--memory` limits, against a staging server (`--allow-host`), or on a CI machine.

**Exit codes for CI:** `0` all flows passed, `1` some failed or the run was stopped early, `2` invalid scenario or options (or a big run without `--yes`), `3` R-Guard could not start or be reached. Ctrl-C stops early and still prints the report.

## Let R-Guard write the scenario: `rguard discover`

Point it at your project folder, an OpenAPI/Swagger file, or your running app. It reads the code locally (nothing is uploaded), finds your endpoints, request fields, validation rules and which routes need a login, picks out the OTP flow, and writes a scenario with test data that passes your validators.

```sh
rguard discover ./my-api                       # NestJS, FastAPI or Express project folder
rguard discover openapi.yaml                   # an OpenAPI 3 / Swagger 2 file
rguard discover http://localhost:8000          # a running app: reads /openapi.json, /api-json, /v3/api-docs, ...
```

```
Found: fastapi (5 endpoints)
  GET    /health
  POST   /api/v1/auth/signup                           {phone, email, password, full_name?, plan?, accept_terms}
  POST   /api/v1/auth/verify/{user_id}                 {code}
  GET    /api/v1/users/me                        auth
  GET    /api/v1/users/{user_id}                 auth

Flow:
  1. signup                POST /api/v1/auth/signup
  2. verify OTP            wait for sms code
  3. verify OTP            POST /api/v1/auth/verify/{user_id}
  4. authenticated check   GET /api/v1/users/me

Wrote rguard.yaml (target http://localhost:8765). Next:
  rguard run rguard.yaml --dry-run
  rguard run rguard.yaml
```

What it understands:

| | Routes | Request fields and rules | Login required |
|---|---|---|---|
| **NestJS** | `@Controller` + `@Get/@Post/...`, `setGlobalPrefix` | DTO classes with class-validator (`@IsEmail`, `@IsPhoneNumber`, `@Length`, `@Matches`, `@IsEnum`, ...), `@ApiProperty({ example })`, `PartialType/PickType/OmitType`, nested DTOs | `@UseGuards(...)` on the method or class, global `APP_GUARD`, `@Public()` |
| **FastAPI** | `@router.post(...)`, `APIRouter(prefix=...)`, `include_router(..., prefix=...)` across files | Pydantic models (`Field`, `constr`, `Annotated`, `Literal`, `Optional`, enums, inheritance), `Form(...)`, `Query(...)` | `Depends(get_current_user)` and similar, router `dependencies=[...]` |
| **Express** | `app.get/post(...)`, `Router()`, `app.use('/prefix', router)` across files, `router.route()` | zod, Joi and express-validator schemas, `req.body` usage in the handler (also in controller files) | auth middleware on the route, the mount, or `router.use(auth)` |
| **OpenAPI / Swagger** | `paths`, `servers` / `basePath` | JSON Schema with `$ref`, `allOf`, `enum`, lengths, patterns, examples | `security` |

Test data: phone, email and code fields use `{{phone}}`, `{{email}}` and `{{otp}}`; usernames are unique per user; passwords are strong; other fields get values that satisfy their type, format, enum, length, range, simple patterns and examples. Optional fields are left out unless they look identity-related. IDs returned by signup (`userId`, ...) are passed on to later steps, and the token from the verify response is used for the authenticated check.

When the guess is wrong, pick the endpoints yourself: `--signup "POST /auth/register" --send-otp "POST /auth/otp" --verify "POST /auth/otp/verify" --me "GET /users/me"`. `--json` prints everything that was found, for tooling. The file it writes is a normal scenario: edit it freely.

## Example: 500 parallel signups from your own test code (Python)

```python
import concurrent.futures, requests
R = "http://127.0.0.1:7878"
run = requests.post(f"{R}/api/runs", json={"count": 500}).json()

def signup(ident):
    requests.post("http://localhost:3000/auth/signup", json={"phone": ident["phone"], "email": ident["email"]})
    otp = requests.get(f"{R}/api/runs/{run['id']}/identities/{ident['index']}/otp", params={"wait": "30s", "channel": "sms"})
    if otp.status_code != 200:
        return False
    r = requests.post("http://localhost:3000/auth/verify", json={"phone": ident["phone"], "code": otp.json()["code"]})
    return r.ok

with concurrent.futures.ThreadPoolExecutor(max_workers=100) as pool:
    results = list(pool.map(signup, run["identities"]))
print(f"{sum(results)}/{len(results)} succeeded")
print(requests.get(f"{R}/api/runs/{run['id']}/report").json())
```

## Development

```sh
cargo test     # unit tests + end-to-end tests (including a 1,000-identity bulk run)
```
