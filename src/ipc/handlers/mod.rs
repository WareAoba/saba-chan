pub mod server;
pub mod instance;
pub mod command;
pub mod managed;
pub mod long_poll;
pub mod client;
pub mod bot;
pub mod config;
pub mod extension;
pub mod relay;
pub mod relay_cache;
pub mod privacy;
pub mod port_check;
pub mod remote_daemon;
pub mod chat;
pub mod backup;
pub mod schedule;
pub mod logs;
pub mod chatbot;
pub mod discord;
pub mod words;
pub mod start_notice;
pub mod events;
pub mod notices;
pub mod migration;
pub mod storage;
pub mod diagnostics;
pub mod guides;
pub mod system;
pub mod uninstall;
pub mod paths;
pub mod autostart;
pub mod maker;
pub mod permissions;
pub mod sandbox;
pub mod actions;
pub mod locales;

/// 본문이 없거나 JSON으로 읽히지 않으면 None인 본문. axum 0.7의 `Option<Json<T>>`와 같다
/// (0.8의 `Option<Json<T>>`는 Content-Type이 있는데 본문이 비었거나 틀리면 400으로 거절한다)
pub struct LooseJson<T>(pub Option<axum::Json<T>>);

impl<T, S> axum::extract::FromRequest<S> for LooseJson<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request(req: axum::extract::Request, state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(axum::Json::<T>::from_request(req, state).await.ok()))
    }
}

pub(crate) use crate::service::{audited, Failure, Outcome};

/// 초기화 요청은 빈 본문만 기본값으로 처리한다. 깨진 JSON으로 전체 초기화를 실행하지 않는다.
fn reset_body(bytes: &[u8]) -> Result<serde_json::Map<String, serde_json::Value>, &'static str> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(serde_json::Map::new());
    }
    match serde_json::from_slice(bytes) {
        Ok(serde_json::Value::Object(body)) => Ok(body),
        Ok(_) => Err("body must be a JSON object"),
        Err(_) => Err("body is not valid JSON"),
    }
}

/// 실패 응답 `{success: false, error, error_code}` (`Failure::coded`). 핸들러가 오류 응답을 만드는 공용 모양
pub(crate) fn error(status: axum::http::StatusCode, code: &str, message: impl Into<String>) -> axum::response::Response {
    use axum::response::IntoResponse;
    Failure::coded(status, code, message).into_response()
}

/// 설정 저장 실패를 응답으로: 그사이 바뀜 409 `settings_changed`(지금 `revision`을 싣는다), 틀린 값 400, 디스크 실패 500 `save_failed`
pub(crate) fn config_error(e: crate::config_store::ConfigStoreError) -> axum::response::Response {
    use crate::config_store::ConfigStoreError;
    use axum::{http::StatusCode, response::IntoResponse};
    match e {
        ConfigStoreError::RevisionConflict(revision) => Failure::new(
            StatusCode::CONFLICT,
            serde_json::json!({ "success": false, "error": "The settings were changed elsewhere; read them again", "error_code": "settings_changed", "revision": revision }),
        )
        .into_response(),
        ConfigStoreError::InvalidRelayUrl(msg) => error(StatusCode::BAD_REQUEST, "invalid_relay_url", msg),
        ConfigStoreError::InvalidData(msg) => error(StatusCode::BAD_REQUEST, "invalid_request", msg),
        e @ (ConfigStoreError::Io(_) | ConfigStoreError::Serialization(_)) => error(StatusCode::INTERNAL_SERVER_ERROR, "save_failed", e.to_string()),
    }
}

/// 서비스 함수의 결과를 HTTP 응답으로 (성공은 200)
pub(crate) fn answer(result: Outcome) -> axum::response::Response {
    use axum::response::IntoResponse;
    match result {
        Ok(body) => axum::Json(body).into_response(),
        Err(failure) => failure.into_response(),
    }
}

impl From<Failure> for crate::ipc::internal::InternalResponse {
    fn from(failure: Failure) -> Self {
        Self { status: failure.status, body: failure.body }
    }
}

impl From<Outcome> for crate::ipc::internal::InternalResponse {
    fn from(result: Outcome) -> Self {
        match result {
            Ok(body) => Self { status: axum::http::StatusCode::OK, body },
            Err(failure) => failure.into(),
        }
    }
}
