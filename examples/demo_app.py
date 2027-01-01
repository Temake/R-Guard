# Demo "app under test" for trying R-Guard. Python 3.9+, standard library only.
#
#   python examples/demo_app.py                 # listens on http://127.0.0.1:3000
#   rguard run examples/signup-otp.yaml         # in another terminal
#
# Endpoints: POST /auth/signup {phone,email}  -> sends an OTP SMS via the Twilio API
#            POST /auth/verify {phone,code}   -> {data: {verified, token}}
#            GET  /users/<id>  (Bearer token) -> 200 if the token belongs to that user
# The "Twilio" it talks to is R-Guard (RGUARD_URL, default http://127.0.0.1:7878).
import json, os, random, threading, urllib.parse, urllib.request, uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
TWILIO = os.environ.get("RGUARD_URL", "http://127.0.0.1:7878")
PORT = int(os.environ.get("PORT", "3000"))
codes, users, tokens, lock = {}, {}, {}, threading.Lock()

class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def send(self, status, obj):
        b = json.dumps(obj).encode()
        self.send_response(status); self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
    def body(self):
        return json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))) or b"{}")
    def do_POST(self):
        b = self.body()
        if self.path == "/auth/signup":
            phone = b["phone"]; code = f"{random.randint(0, 999999):06d}"; uid = str(uuid.uuid4())
            with lock: codes[phone] = code; users[uid] = phone
            data = urllib.parse.urlencode({"To": phone, "From": "+15005550006", "Body": f"Your Acme verification code is {code}"}).encode()
            urllib.request.urlopen(f"{TWILIO}/2010-04-01/Accounts/ACtest/Messages.json", data)
            return self.send(201, {"data": {"id": uid}})
        if self.path == "/auth/verify":
            with lock: ok = codes.get(b["phone"]) == b["code"]
            if not ok: return self.send(401, {"error": "invalid code"})
            tok = uuid.uuid4().hex
            with lock: tokens[tok] = b["phone"]
            return self.send(200, {"data": {"verified": True, "token": tok}})
        self.send(404, {})
    def do_GET(self):
        if self.path.startswith("/users/"):
            tok = self.headers.get("Authorization", "").removeprefix("Bearer ")
            with lock: phone = tokens.get(tok); owner = users.get(self.path.split("/")[2])
            return self.send(200, {"phone": phone}) if phone and phone == owner else self.send(403, {"error": "forbidden"})
        self.send(404, {})

ThreadingHTTPServer.request_queue_size = 512
print(f"demo app on http://127.0.0.1:{PORT} (sending SMS to {TWILIO})", flush=True)
ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
