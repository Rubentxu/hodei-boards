//! End-to-end authorization composition test over the published contracts.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::Extension;
use axum::http::{Request, StatusCode};
use axum::middleware::from_fn_with_state;
use axum::routing::get;
use axum::Router;
use cedar_policy::Entities;
use hodei_authz::cedar::CedarAuthorizer;
use hodei_authz::hrn_mapper::HrnCedarMapper;
use hodei_authz::{
    AccountId, AuthenticationError, Credentials, PrincipalAuthenticator, PrincipalClaims,
    PrincipalId, VerifiedContext,
};
use hodei_authz_axum::authorize_with_state;
use hodei_boards::authz::authorize_state;
use tower::ServiceExt;

struct TestAuthenticator;

#[async_trait]
impl PrincipalAuthenticator for TestAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        let token = match credentials {
            Credentials::Bearer(token) => token.as_str(),
            _ => return Err(AuthenticationError::MissingCredentials),
        };
        let (account, name) = match token {
            "alice" => ("acme", "alice"),
            "bob" => ("acme", "bob"),
            "carol" => ("other", "carol"),
            _ => return Err(AuthenticationError::InvalidCredentials),
        };
        Ok(PrincipalClaims::new(
            PrincipalId::new(format!("hrn:hodei:iam:global:{account}:User/{name}")).unwrap(),
            AccountId::new(account).unwrap(),
        )
        .with_attributes(BTreeMap::new()))
    }
}

const POLICY: &str = r#"
permit(
    principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice",
    action == Boards::Action::"ReadWorkItem",
    resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1"
);
"#;

async fn handler(Extension(context): Extension<VerifiedContext>) -> String {
    context.account().to_string()
}

fn app() -> Router {
    let authorizer = CedarAuthorizer::from_policies_unchecked(
        POLICY,
        Entities::empty(),
        Arc::new(HrnCedarMapper),
    )
    .expect("valid policy");
    let state = authorize_state(Arc::new(TestAuthenticator), Arc::new(authorizer));
    Router::new()
        .route("/work-items/{account}/{*path}", get(handler))
        .layer(from_fn_with_state(state, authorize_with_state))
}

async fn call(method: &str, token: Option<&str>, uri: &str) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&body).to_string())
}

#[tokio::test]
async fn permitted_read_reaches_handler_with_verified_context() {
    let (status, body) = call("GET", Some("alice"), "/work-items/acme/HDB-1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "acme");
}

#[tokio::test]
async fn missing_or_invalid_credentials_are_unauthenticated() {
    let (status, _) = call("GET", None, "/work-items/acme/HDB-1").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call("GET", Some("mallory"), "/work-items/acme/HDB-1").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn denied_actions_and_resources_never_reach_handler() {
    let (status, body) = call("GET", Some("bob"), "/work-items/acme/HDB-1").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, "forbidden");

    let (status, _) = call("GET", Some("alice"), "/work-items/acme/HDB-2").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = call("POST", Some("alice"), "/work-items/acme/HDB-1").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = call("GET", Some("carol"), "/work-items/acme/HDB-1").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
