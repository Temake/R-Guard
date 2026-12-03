import os, random, threading, urllib.parse, urllib.request, uuid

RGUARD = os.environ.get("RGUARD_URL", "http://127.0.0.1:7878")
lock = threading.Lock()
users: dict = {}     # user_id -> {phone, email, verified}
codes: dict = {}     # user_id -> code
tokens: dict = {}    # token -> user_id


def send_sms(to: str, body: str) -> None:
    data = urllib.parse.urlencode({"To": to, "From": "+15005550006", "Body": body}).encode()
    urllib.request.urlopen(f"{RGUARD}/2010-04-01/Accounts/ACfixture/Messages.json", data, timeout=10)


def new_code() -> str:
    return f"{random.randint(0, 999999):06d}"


def new_id() -> str:
    return uuid.uuid4().hex
