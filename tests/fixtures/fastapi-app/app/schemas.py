from enum import Enum
from typing import Annotated, Optional

from pydantic import BaseModel, Field, constr


class Plan(str, Enum):
    FREE = "free"
    PRO = "pro"


class SignupIn(BaseModel):
    phone: str = Field(..., pattern=r"^\+\d{10,15}$", examples=["+2348012345678"])
    email: str = Field(..., pattern=r"^[^@\s]+@[^@\s]+\.[^@\s]+$")
    password: Annotated[str, Field(min_length=12, max_length=64)]
    full_name: Optional[str] = None
    plan: Plan = Plan.FREE
    accept_terms: bool


class SignupOut(BaseModel):
    user_id: str
    status: str = "pending_verification"


class VerifyIn(BaseModel):
    code: constr(min_length=6, max_length=6)


class TokenOut(BaseModel):
    access_token: str
    token_type: str = "bearer"


class Profile(BaseModel):
    user_id: str
    phone: str
    email: str
