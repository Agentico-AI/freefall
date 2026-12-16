"""The real brain with the scripted fake model, for client tests.

Listens on a free loopback port, prints `PORT <n>`, and serves until stdin
closes. No model, no key, no network beyond 127.0.0.1; the task store is in
memory and nothing is written outside --data-dir. Like `freefall serve`, every
handshake must carry `Authorization: Bearer <FREEFALL_BRAIN_TOKEN>` (the test
sets the token in this process's environment); anything else gets 401.

    python clients/scripts/fake_brain.py --data-dir .scratch/fake-brain
"""

import argparse
import asyncio
import hmac
import os
import sys
from http import HTTPStatus

from websockets.asyncio.server import serve

from freefall.config import Config
from freefall.server import Hub


def check_token(token: str):
    want = f"Bearer {token}".encode()

    def process_request(connection, request):
        got = request.headers.get("Authorization", "").encode()
        if not hmac.compare_digest(got, want):
            return connection.respond(HTTPStatus.UNAUTHORIZED, "")
        return None

    return process_request


async def main(args) -> None:
    token = os.environ.get("FREEFALL_BRAIN_TOKEN", "")
    if len(token) < 32:
        sys.exit("fake_brain: set FREEFALL_BRAIN_TOKEN (32+ characters)")
    cfg = Config(provider=args.provider, decider="fake", stt="fake:search", data_dir=args.data_dir)
    hub = Hub(cfg)
    async with serve(
        hub.websocket,
        "127.0.0.1",
        0,
        max_size=8 << 20,
        origins=[None],
        process_request=check_token(token),
    ) as server:
        port = server.sockets[0].getsockname()[1]
        print(f"PORT {port}", flush=True)
        await asyncio.get_running_loop().run_in_executor(None, sys.stdin.read)


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--provider", default="fake:demo")
    ap.add_argument("--data-dir", required=True)
    asyncio.run(main(ap.parse_args()))
