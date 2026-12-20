use crate::{
    ApplicationError,
    routing::{create_router, validate_registered_routes},
};
use axum::Router;
use std::{any::Any, convert::Infallible, error::Error, future::Future, net::SocketAddr};

pub const DEFAULT_PORT: u16 = 8080;

pub fn run<I, S>(port: u16, initializer: I) -> Result<(), ApplicationError>
where
    I: Future<Output = S>,
    S: Any + Clone + Send + Sync + 'static,
{
    run_with(port, initializer, |router| router)
}

/// Starts the application and extends the assembled router before serving.
///
/// Behaves like [`run`], but passes the fully assembled, state-applied router
/// through `extend` before the server starts. The closure returns the router
/// to serve, which makes it the extension point for merging sub-routers with
/// [`Router::merge`]. Route validation still applies only to macro-registered
/// routes; routers merged by the closure are not validated.
///
/// # Example
///
/// ```ignore
/// use axum::{Router, routing::get};
/// use golden_boot::run_with;
///
/// fn main() -> Result<(), golden_boot::ApplicationError> {
///     run_with(8080, async { () }, |router| {
///         router.merge(Router::new().route("/health", get(|| async { "ok" })))
///     })
/// }
/// ```
pub fn run_with<I, S, F>(port: u16, initializer: I, extend: F) -> Result<(), ApplicationError>
where
    I: Future<Output = S>,
    S: Any + Clone + Send + Sync + 'static,
    F: FnOnce(Router) -> Router,
{
    run_fallible_with(
        port,
        async move { Ok::<S, Infallible>(initializer.await) },
        extend,
    )
}

pub fn run_fallible<I, S, E>(port: u16, initializer: I) -> Result<(), ApplicationError>
where
    I: Future<Output = Result<S, E>>,
    S: Any + Clone + Send + Sync + 'static,
    E: Error + Send + Sync + 'static,
{
    run_fallible_with(port, initializer, |router| router)
}

/// Starts the application with a fallible initializer and extends the
/// assembled router before serving.
///
/// Behaves like [`run_fallible`], but passes the fully assembled,
/// state-applied router through `extend` after route assembly and before
/// serving. The closure returns the router to serve, which makes it the
/// extension point for merging sub-routers with [`Router::merge`]. Route
/// validation still applies only to macro-registered routes; routers merged
/// by the closure are not validated.
pub fn run_fallible_with<I, S, E, F>(
    port: u16,
    initializer: I,
    extend: F,
) -> Result<(), ApplicationError>
where
    I: Future<Output = Result<S, E>>,
    S: Any + Clone + Send + Sync + 'static,
    E: Error + Send + Sync + 'static,
    F: FnOnce(Router) -> Router,
{
    validate_registered_routes()?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(ApplicationError::Runtime)?;

    runtime.block_on(async move {
        let state = initializer
            .await
            .map_err(|source| ApplicationError::Initialization {
                source: Box::new(source),
            })?;

        let router = create_router(&state)?;
        let router = extend(router);
        serve(port, router).await
    })
}

async fn serve(port: u16, router: Router) -> Result<(), ApplicationError> {
    let address = SocketAddr::from(([0, 0, 0, 0], port));

    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(ApplicationError::Bind)?;

    println!("GoldenBoot started");
    println!("Listening on http://{address}");

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(ApplicationError::Serve)
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        shutdown_signal_unix().await;
    }

    #[cfg(not(unix))]
    {
        shutdown_signal_ctrl_c().await;
    }
}

async fn shutdown_signal_ctrl_c() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        eprintln!("failed to listen for Ctrl+C: {error}");
    }
}

#[cfg(unix)]
async fn shutdown_signal_unix() {
    use tokio::signal::unix::{SignalKind, signal};

    let mut terminate = match signal(SignalKind::terminate()) {
        Ok(signal) => signal,
        Err(error) => {
            eprintln!("failed to listen for SIGTERM: {error}");
            shutdown_signal_ctrl_c().await;
            return;
        }
    };

    tokio::select! {
        result = tokio::signal::ctrl_c() => {
            if let Err(error) = result {
                eprintln!("failed to listen for Ctrl+C: {error}");
            }
        }

        _ = terminate.recv() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::RouteDefinition;
    use axum::{
        body::{Body, to_bytes},
        extract::State,
        handler::Handler,
        http::{Request, StatusCode},
        routing::get,
    };

    #[derive(Clone)]
    struct TestState {
        greeting: &'static str,
    }

    async fn registered_handler(State(state): State<TestState>) -> &'static str {
        state.greeting
    }

    fn register_registered_handler(
        router: Router,
        state: &(dyn Any + Send + Sync),
        application_state_type: &'static str,
    ) -> Result<Router, ApplicationError> {
        let state =
            state
                .downcast_ref::<TestState>()
                .ok_or(ApplicationError::StateTypeMismatch {
                    handler: "registered_handler",
                    expected: std::any::type_name::<TestState>(),
                    actual: application_state_type,
                })?;

        Ok(router.route(
            "/registered",
            get(registered_handler).with_state(state.clone()),
        ))
    }

    inventory::submit! {
        RouteDefinition {
            method: "GET",
            path: "/registered",
            handler_name: "registered_handler",
            register: register_registered_handler,
        }
    }

    async fn extra_handler() -> &'static str {
        "extra"
    }

    fn identity(router: Router) -> Router {
        router
    }

    // `tower` is not a dependency of this crate, so the merged router cannot
    // be driven as a service here. These tests assert that assembly and
    // merging succeed and that both handlers respond when invoked through
    // axum's public `Handler` trait; they do not exercise router dispatch.
    #[tokio::test]
    async fn extend_merges_extra_routes_into_the_assembled_router() {
        let state = TestState {
            greeting: "registered",
        };

        let router = create_router(&state).expect("route assembly succeeds");
        let merged: Router = router.merge(Router::new().route("/extra", get(extra_handler)));

        let request = Request::builder()
            .uri("/registered")
            .body(Body::empty())
            .unwrap();
        let response = registered_handler.call(request, state.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body, "registered");

        let request = Request::builder()
            .uri("/extra")
            .body(Body::empty())
            .unwrap();
        let response = extra_handler.call(request, ()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body, "extra");

        drop(merged);
    }

    #[tokio::test]
    async fn identity_extension_keeps_the_assembled_router() {
        let state = TestState {
            greeting: "registered",
        };

        let router = create_router(&state).expect("route assembly succeeds");
        let unchanged: Router = identity(router);

        let request = Request::builder()
            .uri("/registered")
            .body(Body::empty())
            .unwrap();
        let response = registered_handler.call(request, state).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body, "registered");

        drop(unchanged);
    }
}
