//! The web server: `GET /health`, `GET /metrics`, the GraphQL API at `/graphql` and the built web UI. A port
//! of `rasl/app/server/` (`app.py`).
//!
//! - `GET /health`: the health report as JSON ([`health`]); 503 when the graph has stalled.
//! - `GET /metrics`: what every node costs and how it fails, and the state of the show and
//!   the config, in the Prometheus text format ([`metrics`]).
//! - `/graphql`: queries and mutations by `POST` with a JSON body, queries by `GET` too (a
//!   mutation by `GET`, or a `POST` of any other body, is refused with 400, as Python's:
//!   no page on another site can change the config), and subscriptions over a
//!   WebSocket that speaks `graphql-transport-ws` only. The socket runs subscriptions and
//!   nothing else (a query or mutation sent as `subscribe` is answered with an error), and an
//!   upgrade whose `Origin` names another host than `Host` is refused with 403, so a page on
//!   another site can neither change the config nor read it through the socket (Python's
//!   strawberry does neither: it runs any operation sent there and checks no `Origin`).
//!   A client that does not offer `graphql-transport-ws` is
//!   accepted and closed with code 4406, and one that sends no `connection_init` within
//!   [`CONNECTION_INIT_WAIT`] is closed with 4408, as Python's (strawberry's defaults). No
//!   GraphiQL page.
//! - Everything else: the built web UI's files, from the directory the command line names
//!   (`RASL_UI_DIR`, else [`default_ui_dir`]) when it exists (as Python serves `rasl/app/ui`
//!   when it is there).
//!
//! The server runs on the control side's tokio tasks, never on the show thread, and reads
//! only what the runtime publishes ([`AppState`]). The editor's part of the schema reads and
//! writes the watched config's files, on blocking threads of that runtime.

pub mod health;
pub mod metrics;
pub mod state;

mod changes;
mod editor;
mod live;
mod preview;
mod schema;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_graphql::parser::types::{DocumentOperations, OperationType};
use async_graphql_axum::{
    rejection, GraphQLProtocol, GraphQLRequest, GraphQLResponse, GraphQLWebSocket,
};
use axum::extract::ws::{CloseFrame, Message, WebSocketUpgrade};
use axum::extract::{FromRequest, FromRequestParts, Request, State};
use axum::http::header::{CONTENT_TYPE, HOST, ORIGIN, SEC_WEBSOCKET_PROTOCOL};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use futures_util::stream::BoxStream;
use futures_util::{SinkExt, StreamExt};

pub use state::AppState;

use schema::RaslSchema;

/// The one WebSocket subprotocol `/graphql` speaks.
pub const SUBPROTOCOL: &str = "graphql-transport-ws";

/// The close code for a client that offers no subprotocol the server speaks.
const SUBPROTOCOL_NOT_ACCEPTABLE: u16 = 4406;

/// How long a subscriber has to send `connection_init` (strawberry's default, which
/// Python's server keeps).
pub const CONNECTION_INIT_WAIT: Duration = Duration::from_secs(60);

/// The close code for a subscriber that sent no `connection_init` in time.
const CONNECTION_INIT_TIMEOUT: u16 = 4408;

/// The schema `/graphql` serves, in GraphQL's schema language (SDL).
pub fn sdl() -> String {
    schema::sdl()
}

/// Where the built web UI is: `web/dist` in the repository this binary was built from, which
/// `pnpm build` in `web/` writes.
pub fn default_ui_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/dist")
}

/// The server's routes over `state`, with the web UI's files from `ui_dir` when it is a
/// directory.
pub fn router(state: AppState, ui_dir: Option<&Path>) -> Router {
    let served = Served {
        schema: schema::schema(state.clone()),
        state,
    };
    let routes = Router::new()
        .route("/health", get(health_route))
        .route("/metrics", get(metrics_route))
        .route("/graphql", get(graphql_get).post(graphql_post))
        .with_state(served);
    match ui_dir.filter(|dir| dir.is_dir()) {
        Some(dir) => routes.fallback_service(tower_http::services::ServeDir::new(dir)),
        None => routes,
    }
}

/// Serve `router` on `listener` until `shutdown` completes.
///
/// # Errors
/// If accepting connections fails.
pub async fn serve(
    listener: tokio::net::TcpListener,
    router: Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await
}

/// What every route reads.
#[derive(Clone)]
struct Served {
    schema: RaslSchema,
    state: AppState,
}

async fn health_route(State(served): State<Served>) -> Response {
    let (code, body) = health::health_response(&served.state.health());
    (code, [(CONTENT_TYPE, "application/json")], body).into_response()
}

async fn metrics_route(State(served): State<Served>) -> Response {
    let body = metrics::Scrape::of(&served.state).text();
    ([(CONTENT_TYPE, metrics::CONTENT_TYPE)], body).into_response()
}

/// A `POST`: JSON only. Any other body (a form, multipart, plain text: what a page on
/// another site can send without asking) is refused with 400, as Python's (strawberry's
/// `Unsupported content type`), so no other site can run a mutation (CSRF).
async fn graphql_post(State(served): State<Served>, request: Request) -> Response {
    if !is_json(request.headers()) {
        return bad_request("Unsupported content type");
    }
    match GraphQLRequest::<rejection::GraphQLRejection>::from_request(request, &()).await {
        Ok(request) => {
            GraphQLResponse::from(served.schema.execute(request.into_inner()).await).into_response()
        }
        Err(rejection) => rejection.into_response(),
    }
}

/// Whether the request's media type is JSON (Python's test: `application/json` in it).
fn is_json(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|media| {
            media
                .trim()
                .to_ascii_lowercase()
                .contains("application/json")
        })
}

/// A refused request: `status` 400 and `reason` as plain text, as Python's.
fn bad_request(reason: &'static str) -> Response {
    (axum::http::StatusCode::BAD_REQUEST, reason).into_response()
}

/// The type of `request`'s selected operation (by `operationName`, else the only one);
/// `None` when the query does not parse or selects no operation.
fn operation_type(request: &async_graphql::Request) -> Option<OperationType> {
    let document = async_graphql::parser::parse_query(&request.query).ok()?;
    match (&document.operations, request.operation_name.as_deref()) {
        (DocumentOperations::Single(op), _) => Some(op.node.ty),
        (DocumentOperations::Multiple(ops), Some(name)) => ops.get(name).map(|op| op.node.ty),
        (DocumentOperations::Multiple(ops), None) if ops.len() == 1 => {
            ops.values().next().map(|op| op.node.ty)
        }
        (DocumentOperations::Multiple(_), None) => None,
    }
}

/// Whether `request` runs a mutation. A query that does not parse is left to the schema to
/// report.
fn is_mutation(request: &async_graphql::Request) -> bool {
    operation_type(request) == Some(OperationType::Mutation)
}

/// A `GET`: a WebSocket upgrade for subscriptions, else a query in the URL. A mutation in
/// the URL is refused with 400, as Python's (`mutations are not allowed when using GET`):
/// a link or an image on another site must not change the config (CSRF).
async fn graphql_get(State(Served { schema, .. }): State<Served>, request: Request) -> Response {
    let (mut parts, body) = request.into_parts();
    let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &()).await;
    match upgrade {
        Ok(_) if !same_origin(&parts.headers) => (
            axum::http::StatusCode::FORBIDDEN,
            "the WebSocket is served only to pages of this server",
        )
            .into_response(),
        Ok(ws) => subscribe(schema, ws, offers_subprotocol(&parts.headers)).await,
        Err(_) => match GraphQLRequest::<rejection::GraphQLRejection>::from_request(
            Request::from_parts(parts, body),
            &(),
        )
        .await
        {
            Ok(request) => {
                let request = request.into_inner();
                if is_mutation(&request) {
                    return bad_request("mutations are not allowed when using GET");
                }
                GraphQLResponse::from(schema.execute(request).await).into_response()
            }
            Err(rejection) => rejection.into_response(),
        },
    }
}

/// Whether a WebSocket upgrade may be served: it has no `Origin` (not a browser), or its
/// `Origin` names the host and port of `Host`. A browser lets any page open a socket to any
/// server and sends the page's origin; a page of this server's own UI names this server.
/// The scheme's default port is the same as none. A `null` or unparsable `Origin` is refused.
fn same_origin(headers: &axum::http::HeaderMap) -> bool {
    let Some(origin) = headers.get(ORIGIN) else {
        return true;
    };
    let (Ok(origin), Some(Ok(host))) = (origin.to_str(), headers.get(HOST).map(|h| h.to_str()))
    else {
        return false;
    };
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    let default_port = match scheme.to_ascii_lowercase().as_str() {
        "http" => ":80",
        "https" => ":443",
        _ => return false,
    };
    let bare = |a: &str| {
        let a = a.to_ascii_lowercase();
        match a.strip_suffix(default_port) {
            Some(stripped) => stripped.to_string(),
            None => a,
        }
    };
    !authority.is_empty() && !authority.contains('/') && bare(authority) == bare(host)
}

fn offers_subprotocol(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get_all(SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|p| p.trim() == SUBPROTOCOL)
}

/// `graphql-transport-ws`, as `async-graphql`'s extractor names it.
async fn transport_ws() -> Option<GraphQLProtocol> {
    let (mut parts, ()) = axum::http::Request::builder()
        .header(SEC_WEBSOCKET_PROTOCOL, SUBPROTOCOL)
        .body(())
        .ok()?
        .into_parts();
    GraphQLProtocol::from_request_parts(&mut parts, &())
        .await
        .ok()
}

async fn subscribe(schema: RaslSchema, ws: WebSocketUpgrade, offered: bool) -> Response {
    let protocol = if offered { transport_ws().await } else { None };
    let ws = ws.protocols([SUBPROTOCOL]);
    match protocol {
        Some(protocol) => ws.on_upgrade(move |socket| {
            serve_subscriber(socket, SubscriptionsOnly(schema), protocol)
        }),
        None => ws.on_upgrade(|mut socket| async move {
            let close = CloseFrame {
                code: SUBPROTOCOL_NOT_ACCEPTABLE,
                reason: "Subprotocol not acceptable".into(),
            };
            let _ = socket.send(Message::Close(Some(close))).await;
        }),
    }
}

/// The schema as the WebSocket serves it: subscriptions only. A query or mutation sent as
/// `subscribe` is answered with one error and runs nothing; queries and mutations go by
/// `POST` (or a query by `GET`), where the CSRF checks are. The UI sends only subscriptions
/// over the socket (`subscribe` in `web/src/api.ts`).
#[derive(Clone)]
struct SubscriptionsOnly(RaslSchema);

/// The error a non-subscription operation on the socket gets.
const SUBSCRIPTIONS_ONLY: &str =
    "only subscriptions are served over the WebSocket; send queries and mutations by POST";

impl async_graphql::Executor for SubscriptionsOnly {
    async fn execute(&self, _request: async_graphql::Request) -> async_graphql::Response {
        // The socket runs every operation as a stream (`execute_stream`); nothing calls this
        refused_on_socket()
    }

    fn execute_stream(
        &self,
        request: async_graphql::Request,
        session_data: Option<std::sync::Arc<async_graphql::Data>>,
    ) -> BoxStream<'static, async_graphql::Response> {
        if operation_type(&request) == Some(OperationType::Subscription) {
            async_graphql::Executor::execute_stream(&self.0, request, session_data)
        } else {
            futures_util::stream::once(std::future::ready(refused_on_socket())).boxed()
        }
    }
}

fn refused_on_socket() -> async_graphql::Response {
    async_graphql::Response::from_errors(vec![async_graphql::ServerError::new(
        SUBSCRIPTIONS_ONLY,
        None,
    )])
}

/// Serve one `graphql-transport-ws` subscriber until it leaves, closing it with 4408 if it
/// sends no `connection_init` within [`CONNECTION_INIT_WAIT`].
async fn serve_subscriber(
    socket: axum::extract::ws::WebSocket,
    schema: SubscriptionsOnly,
    protocol: GraphQLProtocol,
) {
    let (mut sink, stream) = socket.split();
    let (initialised, init) = tokio::sync::oneshot::channel::<()>();
    let timed_out = {
        let served = GraphQLWebSocket::new_with_pair(&mut sink, stream, schema, protocol)
            .on_connection_init(move |_| async move {
                let _ = initialised.send(());
                Ok(async_graphql::Data::default())
            })
            .serve();
        let unacknowledged = async {
            if tokio::time::timeout(CONNECTION_INIT_WAIT, init)
                .await
                .is_ok()
            {
                // Initialised (or gone): the subscriber is served until it leaves
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            () = served => false,
            () = unacknowledged => true,
        }
    };
    if timed_out {
        let close = CloseFrame {
            code: CONNECTION_INIT_TIMEOUT,
            reason: "Connection initialisation timeout".into(),
        };
        let _ = sink.send(Message::Close(Some(close))).await;
    }
}
