from fastapi import Header, HTTPException

from app import store


def get_current_user(authorization: str = Header(default="")) -> str:
    token = authorization.removeprefix("Bearer ").strip()
    with store.lock:
        user_id = store.tokens.get(token)
    if not user_id:
        raise HTTPException(status_code=401, detail="not authenticated")
    return user_id
