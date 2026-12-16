"""The brain's WebSocket token: where it lives, how clients read it, how the
handshake checks it.

`freefall serve` takes the token from FREEFALL_BRAIN_TOKEN (32+ printable
ASCII characters, no spaces) or makes a random one, writes it owner-only to
`token_path(port)` and asks every handshake for `Authorization: Bearer
<token>`. A handshake without it gets a bare HTTP 401 before any session
exists. The token is a secret: it is never logged or put in an error message.
"""

from __future__ import annotations

import hmac
import os
import secrets
import sys
import tempfile
from http import HTTPStatus
from pathlib import Path

TOKEN_ENV = "FREEFALL_BRAIN_TOKEN"
LOOPBACK_HOSTS = ("127.0.0.1", "::1", "localhost")
_MIN_LEN = 32


class TokenError(ValueError):
    """A FREEFALL_BRAIN_TOKEN the brain will not use. Never holds the value."""


def token_dir() -> Path:
    """The per-user folder for brain tokens: %LOCALAPPDATA%\\Freefall on
    Windows, ~/Library/Application Support/Freefall on macOS, else
    $XDG_RUNTIME_DIR/freefall or ~/.local/state/freefall."""
    if sys.platform == "win32":
        base = os.environ.get("LOCALAPPDATA") or str(Path.home() / "AppData" / "Local")
        return Path(base) / "Freefall"
    if sys.platform == "darwin":
        return Path.home() / "Library" / "Application Support" / "Freefall"
    runtime = os.environ.get("XDG_RUNTIME_DIR")
    if runtime and Path(runtime).is_absolute():
        return Path(runtime) / "freefall"
    return Path.home() / ".local" / "state" / "freefall"


def token_path(port: int) -> Path:
    """Where the brain on `port` keeps its token (see token_dir)."""
    return token_dir() / f"brain-{int(port)}.token"


def check_host(host: str) -> str:
    """`host` when it is a loopback name the brain may bind, else ValueError:
    the brain's WebSocket carries the screen and runs input, so it never
    listens on a network address."""
    if host not in LOOPBACK_HOSTS:
        raise ValueError(
            f"--host must be one of {', '.join(LOOPBACK_HOSTS)}: the brain only listens on this computer. "
            "To reach it from another machine, use an SSH tunnel (ssh -L 8765:127.0.0.1:8765 host)."
        )
    return host


def _valid(token: str) -> bool:
    return len(token) >= _MIN_LEN and token.isascii() and token.isprintable() and " " not in token


def brain_token(env=None) -> str:
    """The token `freefall serve` uses: FREEFALL_BRAIN_TOKEN when set, else a
    new random one. TokenError (without the value) for an unusable env token."""
    env = os.environ if env is None else env
    given = env.get(TOKEN_ENV)
    if given is None or given == "":
        if given == "":
            raise TokenError(f"{TOKEN_ENV} is set but empty; unset it or give it 32+ random characters")
        return secrets.token_urlsafe(32)
    if not _valid(given):
        raise TokenError(f"{TOKEN_ENV} must be 32 or more printable ASCII characters with no spaces")
    return given


def read_token(port: int, env=None) -> str | None:
    """The token a client sends to the brain on `port`: FREEFALL_BRAIN_TOKEN
    when set, else the brain's token file, else None (no brain wrote one)."""
    env = os.environ if env is None else env
    if env.get(TOKEN_ENV):
        return env[TOKEN_ENV]
    try:
        token = token_path(port).read_text(encoding="utf-8").strip()
    except (OSError, UnicodeDecodeError):
        return None
    return token or None


def auth_headers(port: int, env=None) -> dict[str, str]:
    """{"Authorization": "Bearer <token>"} for the brain on `port`, or {}."""
    token = read_token(port, env)
    return {"Authorization": f"Bearer {token}"} if token else {}


def _private_dir(directory: Path) -> None:
    """Make the token folder; on POSIX it must be the user's own, 0700."""
    if sys.platform == "win32":
        directory.mkdir(parents=True, exist_ok=True)  # under the user's own LocalAppData
        return
    directory.parent.mkdir(parents=True, exist_ok=True)
    directory.mkdir(mode=0o700, exist_ok=True)
    info = directory.stat()
    if info.st_uid != os.getuid():
        raise PermissionError(f"{directory} belongs to another user")
    if info.st_mode & 0o077:
        directory.chmod(0o700)


def write_token(port: int, token: str) -> Path:
    """Write `token` to token_path(port) atomically (temp file in the same
    folder, then os.replace), 0600 on POSIX. Returns the path."""
    path = token_path(port)
    _private_dir(path.parent)
    fd, name = tempfile.mkstemp(dir=str(path.parent), prefix=path.name + ".", suffix=".tmp")
    tmp = Path(name)
    try:
        if sys.platform != "win32":
            os.fchmod(fd, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(token)
        os.replace(tmp, path)
    except BaseException:
        tmp.unlink(missing_ok=True)
        raise
    return path


def remove_token(port: int, token: str) -> None:
    """Delete the token file, but only while it still holds `token`: a newer
    brain on the same port may have written its own."""
    path = token_path(port)
    try:
        if hmac.compare_digest(path.read_text(encoding="utf-8").strip().encode(), token.encode()):
            path.unlink()
    except (OSError, UnicodeDecodeError):
        pass


def authorizer(token: str):
    """A websockets `process_request` hook: None (go on) when the handshake
    carries exactly one `Authorization: Bearer <token>`, else a bare 401."""
    expected = f"Bearer {token}".encode()

    def check(connection, request):
        values = request.headers.get_all("Authorization")
        if len(values) == 1 and hmac.compare_digest(values[0].encode("utf-8", "surrogateescape"), expected):
            return None
        return connection.respond(HTTPStatus.UNAUTHORIZED, "")

    return check
