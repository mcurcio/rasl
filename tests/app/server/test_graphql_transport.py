"""What ``/graphql`` serves to whom, against the real server (uvicorn on a free port):
the WebSocket runs subscriptions only and refuses pages of other sites, and the HTTP
routes refuse a mutation by ``GET`` or in a body that is not JSON (rasl-x4hh)."""

from __future__ import annotations

import json
import socket
import threading
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from pathlib import Path
from typing import Iterator

import pytest
import uvicorn
from websockets.exceptions import InvalidStatus
from websockets.sync.client import ClientConnection, connect

from rasl.app.server.app import create_app
from rasl.app.server.graphql_router import same_origin
from rasl.config import ConfigSession
from rasl.runtime import Runtime

CONFIG = """\
graph {
    node cron minute * * * * *;
    node ConsoleSink sink {
        fps 1;
        connect minute;
    }
}
"""

APPLY = """
mutation($v: String!) {
  applyEdits(baseVersion: $v, edits: [{removeNode: {id: "sink"}}]) { ok saved }
}
"""


@dataclass
class Served:
    """A running server: its port and the config file it edits."""

    port: int
    config: Path

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.port}/graphql"


@pytest.fixture
def served(tmp_path: Path) -> Iterator[Served]:
    config = tmp_path / "rasl.conf"
    config.write_text(CONFIG)
    session = ConfigSession(config)
    app = create_app(Runtime(session.plan), session.plan, session)
    # Bound and listening before the server starts, so no request races its start
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    sock.listen()
    server = uvicorn.Server(uvicorn.Config(app, log_level="warning", lifespan="off"))
    thread = threading.Thread(target=server.run, kwargs={"sockets": [sock]})
    thread.start()
    try:
        yield Served(port=sock.getsockname()[1], config=config)
    finally:
        server.should_exit = True
        thread.join()
        sock.close()


def _post(served: Served, body: bytes, content_type: str) -> tuple[int, bytes]:
    request = urllib.request.Request(served.url, data=body, headers={"content-type": content_type})
    try:
        with urllib.request.urlopen(request, timeout=5) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def _version(served: Served) -> str:
    status, body = _post(served, json.dumps({"query": "{ configGraph { version } }"}).encode(), "application/json")
    assert status == 200, body
    return json.loads(body)["data"]["configGraph"]["version"]


def _open(served: Served, **kwargs) -> ClientConnection:
    ws = connect(
        f"ws://127.0.0.1:{served.port}/graphql", subprotocols=["graphql-transport-ws"], open_timeout=5, **kwargs
    )
    ws.send(json.dumps({"type": "connection_init"}))
    assert json.loads(ws.recv(timeout=5)) == {"type": "connection_ack"}
    return ws


def _first_answer(ws: ClientConnection, query: str, **variables) -> dict:
    ws.send(json.dumps({"id": "1", "type": "subscribe", "payload": {"query": query, "variables": variables}}))
    return json.loads(ws.recv(timeout=5))


SUBSCRIPTIONS_ONLY = "only subscriptions are served over the WebSocket; send queries and mutations by POST"


def test_a_mutation_over_the_socket_is_refused_and_writes_nothing(served: Served) -> None:
    version = _version(served)
    with _open(served) as ws:
        answer = _first_answer(ws, APPLY, v=version)
    assert answer == {"id": "1", "type": "error", "payload": [{"message": SUBSCRIPTIONS_ONLY}]}
    assert served.config.read_text() == CONFIG


def test_a_query_over_the_socket_is_refused(served: Served) -> None:
    with _open(served) as ws:
        answer = _first_answer(ws, "{ health { status } }")
    assert answer == {"id": "1", "type": "error", "payload": [{"message": SUBSCRIPTIONS_ONLY}]}


@pytest.mark.parametrize("origin", [None, "same", "HTTP://127.0.0.1:{port}"])
def test_the_uis_subscriptions_run_for_its_own_pages_and_non_browsers(served: Served, origin: str | None) -> None:
    if origin == "same":
        origin = "http://127.0.0.1:{port}"
    kwargs = {} if origin is None else {"origin": origin.format(port=served.port)}
    with _open(served, **kwargs) as ws:
        # The two subscriptions js/packages/web/src/api.ts sends
        config = _first_answer(ws, "subscription { configChanged { version lastReloadOk lastReloadError } }")
        ws.send(json.dumps({"id": "2", "type": "subscribe", "payload": {
            "query": "subscription { metricsStream(intervalMs: 1000) "
                     "{ nodes { nodeId successRate avgExecutionTimeMs lastError handleCount } } }"}}))
        metrics = json.loads(ws.recv(timeout=5))
    assert config["type"] == "next" and config["payload"]["data"]["configChanged"]["version"] == _version(served)
    assert metrics == {"id": "2", "type": "next", "payload": {"data": {"metricsStream": {"nodes": []}}}}


@pytest.mark.parametrize(
    ("origin", "headers"),
    [
        ("http://evil.example", {}),
        ("http://evil.example", {"X-Forwarded-Host": "evil.example"}),
        ("http://127.0.0.1:1", {}),
        ("https://127.0.0.1:{port}.evil.example", {}),
        ("null", {}),
    ],
)
def test_a_page_of_another_site_cannot_open_the_socket(served: Served, origin: str, headers: dict) -> None:
    with pytest.raises(InvalidStatus) as refused:
        connect(
            f"ws://127.0.0.1:{served.port}/graphql",
            subprotocols=["graphql-transport-ws"],
            origin=origin.format(port=served.port),
            additional_headers=headers,
            open_timeout=5,
        )
    assert refused.value.response.status_code == 403


@pytest.mark.parametrize(
    ("content_type", "body"),
    [
        ("text/plain", json.dumps({"query": APPLY})),
        ("application/x-www-form-urlencoded", urllib.parse.urlencode({"query": APPLY})),
        ("multipart/form-data; boundary=x", f'--x\r\nContent-Disposition: form-data; name="query"\r\n\r\n{APPLY}\r\n--x--'),
    ],
)
def test_a_post_that_is_not_json_is_refused(served: Served, content_type: str, body: str) -> None:
    # What a form or a script on another site can send without asking the server first
    status, answer = _post(served, body.encode(), content_type)
    assert (status, answer) == (400, b"Unsupported content type")
    assert served.config.read_text() == CONFIG


def test_a_mutation_by_get_is_refused_and_a_query_by_get_runs(served: Served) -> None:
    def get(query: str, **variables) -> tuple[int, bytes]:
        params = urllib.parse.urlencode({"query": query, "variables": json.dumps(variables)})
        try:
            with urllib.request.urlopen(f"{served.url}?{params}", timeout=5) as response:
                return response.status, response.read()
        except urllib.error.HTTPError as error:
            return error.code, error.read()

    assert get(APPLY, v=_version(served)) == (400, b"mutations are not allowed when using GET")
    assert served.config.read_text() == CONFIG
    status, body = get("{ health { status } }")
    assert status == 200 and json.loads(body)["data"]["health"]["status"]


@pytest.mark.parametrize(
    ("origin", "host", "allowed"),
    [
        (None, "rasl:8080", True),
        ("http://rasl:8080", "rasl:8080", True),
        ("HTTP://RASL:8080", "rasl:8080", True),
        ("http://rasl", "rasl:80", True),
        ("http://rasl:80", "rasl", True),
        ("https://rasl:443", "RASL", True),
        ("https://rasl", "rasl:80", False),
        ("http://[::1]:8080", "[::1]:8080", True),
        ("http://[::1]", "[::1]:80", True),
        ("http://[::1]:8080", "[::2]:8080", False),
        ("http://rasl:8081", "rasl:8080", False),
        ("http://rasl:8080/", "rasl:8080", False),
        ("ws://rasl:8080", "rasl:8080", False),
        ("null", "rasl:8080", False),
        ("http://", "", False),
        ("http://rasl:8080", None, False),
    ],
)
def test_same_origin(origin: str | None, host: str | None, allowed: bool) -> None:
    assert same_origin(origin, host) is allowed
