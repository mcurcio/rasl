//! The web server: `GET /health`, the GraphQL API at `/graphql` and the built web UI. A port
//! of `rasl/app/server/` (`app.py`).
//!
//! - `GET /health`: the health report as JSON ([`health`]); 503 when the graph has stalled.
//! - `/graphql`: queries and mutations by `POST` with a JSON body, queries by `GET` too (a
//!   mutation by `GET`, or a `POST` of any other body, is refused with 400, as Python's:
//!   no page on another site can change the config), and subscriptions over a
//!   WebSocket that speaks `graphql-transport-ws` only; a client that does not offer it is
//!   accepted and closed with code 4406, and one that sends no `connection_init` within
//!   [`CONNECTION_INIT_WAIT`] is closed with 4408, as Python's (strawberry's defaults). No
//!   GraphiQL page.
//! - Everything else: the built web UI's files, from [`default_ui_dir`] when it exists (as
//!   Python serves `rasl/app/ui` when it is there).
//!
//! The server runs on the control side's tokio tasks, never on the show thread, and reads
//! only what the runtime publishes ([`AppState`]). The editor's part of the schema reads and
//! writes the watched config's files, on blocking threads of that runtime.

pub mod health;
pub mod state;

mod editor;
mod schema;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_graphql_axum::{
    rejection, GraphQLProtocol, GraphQLRequest, GraphQLResponse, GraphQLWebSocket,
};
use axum::extract::ws::{CloseFrame, Message, WebSocketUpgrade};
use axum::extract::{FromRequest, FromRequestParts, Request, State};
use axum::http::header::{CONTENT_TYPE, SEC_WEBSOCKET_PROTOCOL};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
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

/// Where the built web UI is: `src/rasl/app/ui` in the repository this binary was built
/// from, which `pnpm build` in `js/` writes.
pub fn default_ui_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src/rasl/app/ui")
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

/// Whether `request` runs a mutation: its selected operation (by `operationName`, else
/// the only one) is one. A query that does not parse is left to the schema to report.
fn is_mutation(request: &async_graphql::Request) -> bool {
    use async_graphql::parser::types::{DocumentOperations, OperationType};
    let Ok(document) = async_graphql::parser::parse_query(&request.query) else {
        return false;
    };
    let ty = match (&document.operations, request.operation_name.as_deref()) {
        (DocumentOperations::Single(op), _) => Some(op.node.ty),
        (DocumentOperations::Multiple(ops), Some(name)) => ops.get(name).map(|op| op.node.ty),
        (DocumentOperations::Multiple(ops), None) if ops.len() == 1 => {
            ops.values().next().map(|op| op.node.ty)
        }
        (DocumentOperations::Multiple(_), None) => None,
    };
    ty == Some(OperationType::Mutation)
}

/// A `GET`: a WebSocket upgrade for subscriptions, else a query in the URL. A mutation in
/// the URL is refused with 400, as Python's (`mutations are not allowed when using GET`):
/// a link or an image on another site must not change the config (CSRF).
async fn graphql_get(State(Served { schema, .. }): State<Served>, request: Request) -> Response {
    let (mut parts, body) = request.into_parts();
    let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &()).await;
    match upgrade {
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
        Some(protocol) => ws.on_upgrade(move |socket| serve_subscriber(socket, schema, protocol)),
        None => ws.on_upgrade(|mut socket| async move {
            let close = CloseFrame {
                code: SUBPROTOCOL_NOT_ACCEPTABLE,
                reason: "Subprotocol not acceptable".into(),
            };
            let _ = socket.send(Message::Close(Some(close))).await;
        }),
    }
}

/// Serve one `graphql-transport-ws` subscriber until it leaves, closing it with 4408 if it
/// sends no `connection_init` within [`CONNECTION_INIT_WAIT`].
async fn serve_subscriber(
    socket: axum::extract::ws::WebSocket,
    schema: RaslSchema,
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
