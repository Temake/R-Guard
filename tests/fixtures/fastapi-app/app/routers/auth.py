from fastapi import APIRouter, HTTPException

from app import store
from app.schemas import SignupIn, SignupOut, TokenOut, VerifyIn

router = APIRouter(prefix="/auth", tags=["auth"])


@router.post("/signup", response_model=SignupOut, status_code=201)
def signup(body: SignupIn):
    if not body.accept_terms:
        raise HTTPException(status_code=422, detail="terms must be accepted")
    user_id = store.new_id()
    code = store.new_code()
    with store.lock:
        store.users[user_id] = {"phone": body.phone, "email": body.email, "verified": False}
        store.codes[user_id] = code
    store.send_sms(body.phone, f"Your Fixture verification code is {code}. It expires in 10 minutes.")
    return SignupOut(user_id=user_id)


@router.post("/verify/{user_id}", response_model=TokenOut)
def verify(user_id: str, payload: VerifyIn):
    with store.lock:
        expected = store.codes.get(user_id)
    if expected is None or payload.code != expected:
        raise HTTPException(status_code=400, detail="invalid code")
    token = store.new_id()
    with store.lock:
        store.users[user_id]["verified"] = True
        store.tokens[token] = user_id
        del store.codes[user_id]
    return TokenOut(access_token=token)
