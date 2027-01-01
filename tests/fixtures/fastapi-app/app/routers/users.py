from fastapi import APIRouter, Depends

from app import store
from app.deps import get_current_user
from app.schemas import Profile

router = APIRouter(prefix="/users", tags=["users"])


@router.get("/me", response_model=Profile)
def me(user_id: str = Depends(get_current_user)):
    with store.lock:
        u = store.users[user_id]
    return Profile(user_id=user_id, phone=u["phone"], email=u["email"])


@router.get("/{user_id}", response_model=Profile)
def get_user(user_id: str, current: str = Depends(get_current_user)):
    with store.lock:
        u = store.users[user_id]
    return Profile(user_id=user_id, phone=u["phone"], email=u["email"])
