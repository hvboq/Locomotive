use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use tracing::error;

#[derive(Debug)]
pub enum AppError {
    BadRequest(String),
    Unauthorized(String),
    SteamApiKeyMissing,
    PrivateProfile,
    SteamUserNotFound(String),
    NotFound(String),
    SteamUpstream(String),
    Internal(String),
}

#[derive(Serialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Serialize)]
struct ErrorBody {
    code: &'static str,
    message: String,
}

impl AppError {
    pub fn code(&self) -> &'static str {
        match self {
            AppError::BadRequest(_) => "BAD_REQUEST",
            AppError::Unauthorized(_) => "UNAUTHORIZED",
            AppError::SteamApiKeyMissing => "STEAM_API_KEY_MISSING",
            AppError::PrivateProfile => "PRIVATE_PROFILE",
            AppError::SteamUserNotFound(_) => "STEAM_USER_NOT_FOUND",
            AppError::NotFound(_) => "NOT_FOUND",
            AppError::SteamUpstream(_) => "STEAM_UPSTREAM_ERROR",
            AppError::Internal(_) => "INTERNAL_ERROR",
        }
    }

    pub fn status_code(&self) -> StatusCode {
        match self {
            AppError::BadRequest(_) => StatusCode::BAD_REQUEST,
            AppError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            AppError::SteamApiKeyMissing => StatusCode::SERVICE_UNAVAILABLE,
            AppError::PrivateProfile => StatusCode::FORBIDDEN,
            AppError::SteamUserNotFound(_) | AppError::NotFound(_) => StatusCode::NOT_FOUND,
            AppError::SteamUpstream(_) => StatusCode::BAD_GATEWAY,
            AppError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn message(&self) -> String {
        match self {
            AppError::BadRequest(msg)
            | AppError::Unauthorized(msg)
            | AppError::SteamUserNotFound(msg)
            | AppError::NotFound(msg)
            | AppError::SteamUpstream(msg) => msg.clone(),
            AppError::Internal(_) => {
                "서버 내부 오류가 발생했습니다. 잠시 후 다시 시도해 주세요.".to_string()
            }
            AppError::SteamApiKeyMissing => {
                "서버에 STEAM_API_KEY가 설정되어 있지 않습니다. 데모 라이브러리 모드를 사용하거나 backend/.env에 Steam Web API 키를 설정해 주세요.".to_string()
            }
            AppError::PrivateProfile => {
                "이 Steam 계정의 게임 라이브러리가 비공개 상태입니다. Steam에서 [프로필 수정 > 공개 설정 > 게임 세부 정보: 공개]로 변경한 뒤 다시 시도해 주세요.".to_string()
            }
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        if let AppError::Internal(ref detail) = self {
            error!(error = %detail, "Internal server error");
        }
        let status = self.status_code();
        let code = self.code();
        let message = self.message();
        (
            status,
            Json(ErrorEnvelope {
                error: ErrorBody { code, message },
            }),
        )
            .into_response()
    }
}
