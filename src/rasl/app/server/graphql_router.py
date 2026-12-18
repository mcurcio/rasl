"""The ``/graphql`` endpoint's transport rules: who may open the WebSocket and what it runs.

A browser lets any page open a WebSocket to any server, and sends no CORS preflight for it,
so the socket is where another site could reach the editor's mutations. Two rules close it:

- The socket runs subscriptions only. A query or mutation sent as ``subscribe`` is answered
  with one ``error`` message and runs nothing; queries and mutations go by HTTP, where
  Strawberry refuses a mutation by ``GET`` and a ``POST`` body that is not JSON (what a page
  on another site can send without asking).
- An upgrade whose ``Origin`` names another host than ``Host`` is refused with 403. A page of
  this server's own UI names this server; a client that is not a browser sends no ``Origin``.

The Rust server gets the same rules with its editor API (rasl PR 56).

The socket rule overrides Strawberry's handler internals (``run_operation``, ``run``); the
live-server tests in ``tests/app/server/test_graphql_transport.py`` fail if a Strawberry
upgrade changes them.
"""

from __future__ import annotations

import asyncio
from typing import Any

from graphql import GraphQLError
from starlette.responses import PlainTextResponse
from starlette.websockets import WebSocket
from strawberry.fastapi import GraphQLRouter
from strawberry.subscriptions import GRAPHQL_TRANSPORT_WS_PROTOCOL
from strawberry.subscriptions.protocols.graphql_transport_ws.handlers import (
    BaseGraphQLTransportWSHandler,
    Operation,
)
from strawberry.types.graphql import OperationType
from strawberry.types.unset import UNSET

SUBSCRIPTIONS_ONLY = "only subscriptions are served over the WebSocket; send queries and mutations by POST"
"""The error a query or mutation sent over the socket gets."""

FOREIGN_ORIGIN = "the WebSocket is served only to pages of this server"
"""The body of the 403 a page of another site gets."""

_DEFAULT_PORTS = {"http": ":80", "https": ":443"}


def same_origin(origin: str | None, host: str | None) -> bool:
    """Whether a WebSocket upgrade with these ``Origin`` and ``Host`` headers may be served.

    True when there is no ``Origin`` (not a browser), or when the origin's host and port are
    ``host``'s: compared without case, with the scheme's default port the same as none, and
    IPv6 addresses kept in their brackets. ``X-Forwarded-Host`` is not read: a proxy in front
    must pass ``Host`` on. False for ``null``, a scheme other than http or https, an origin
    with a path, or a missing ``Host``.
    """
    if origin is None:
        return True
    if host is None:
        return False
    scheme, separator, authority = origin.partition("://")
    default_port = _DEFAULT_PORTS.get(scheme.lower())
    if not separator or default_port is None or not authority or "/" in authority:
        return False

    def bare(value: str) -> str:
        value = value.lower()
        return value.removesuffix(default_port)

    return bare(authority) == bare(host)


class SubscriptionsOnlyHandler(BaseGraphQLTransportWSHandler[Any, Any]):
    """``graphql-transport-ws`` that runs subscriptions and refuses every other operation."""

    async def run_operation(self, operation: Operation[Any, Any]) -> None:
        """Run ``operation`` if it is a subscription; else answer it with ``SUBSCRIPTIONS_ONLY``
        as the protocol's ``error`` message, which ends that operation, and run nothing."""
        if operation.operation_type is OperationType.SUBSCRIPTION:
            await super().run_operation(operation)
            return
        try:
            await operation.send_initial_errors([GraphQLError(SUBSCRIPTIONS_ONLY)])
        finally:
            # As the base class does, so the handler reaps the finished task
            task = asyncio.current_task()
            if task is not None:
                self.completed_tasks.append(task)


class RaslGraphQLRouter(GraphQLRouter[Any, Any]):
    """Strawberry's FastAPI router with the socket rules of this module.

    The socket speaks ``graphql-transport-ws`` only (the other protocol's handler would not
    keep the subscriptions-only rule), runs subscriptions only, and refuses another site's
    pages with 403 before it is accepted.
    """

    graphql_transport_ws_handler_class = SubscriptionsOnlyHandler

    def __init__(self, schema: Any, **kwargs: Any) -> None:
        """Take ``GraphQLRouter``'s arguments, except the subscription protocols, which are fixed."""
        super().__init__(schema, subscription_protocols=(GRAPHQL_TRANSPORT_WS_PROTOCOL,), **kwargs)

    async def run(self, request: Any, context: Any = UNSET, root_value: Any = UNSET) -> Any:
        """Serve ``request``; a WebSocket upgrade from a page of another site gets a 403 response
        with ``FOREIGN_ORIGIN`` and is never accepted."""
        if isinstance(request, WebSocket) and not same_origin(
            request.headers.get("origin"), request.headers.get("host")
        ):
            await request.send_denial_response(PlainTextResponse(FOREIGN_ORIGIN, status_code=403))
            return request
        return await super().run(request, context=context, root_value=root_value)
