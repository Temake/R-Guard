# Test fixture: a FastAPI app with phone signup + SMS OTP, laid out like a real project.
# Run: uvicorn app.main:app --port 8765   (R-Guard must be on RGUARD_URL, default http://127.0.0.1:7878)
import uvicorn
from fastapi import FastAPI

from app.routers import auth, users

app = FastAPI(title="fixture")
app.include_router(auth.router, prefix="/api/v1")
app.include_router(users.router, prefix="/api/v1")


@app.get("/health")
def health():
    return {"ok": True}


if __name__ == "__main__":
    uvicorn.run("app.main:app", host="127.0.0.1", port=8765)
