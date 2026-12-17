use std::env;
use std::path::PathBuf;
use tracing::warn;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub port: u16,
    pub public_url: String,
    pub steam_api_key: Option<String>,
    pub session_secret: String,
    pub database_path: String,
    pub frontend_dist_dir: PathBuf,
}

impl AppConfig {
    /// Load configuration from environment variables and optional `.env` files.
    pub fn from_env() -> Self {
        if dotenvy::dotenv().is_err() {
            let _ = dotenvy::from_filename("../.env");
        }

        let port = env::var("PORT")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .unwrap_or(3001);

        let public_url = env::var("PUBLIC_URL")
            .ok()
            .map(|v| v.trim().trim_end_matches('/').to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "http://localhost:5173".to_string());

        let steam_api_key = env::var("STEAM_API_KEY")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());

        let session_secret = env::var("SESSION_SECRET")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                warn!(
                    "SESSION_SECRET is not set; generating an ephemeral secret for this runtime"
                );
                format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
            });

        let database_path = env::var("DATABASE_PATH")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "data/cache.db".to_string());

        let frontend_dist_dir = env::var("FRONTEND_DIST_DIR")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("../frontend/dist"));

        Self {
            port,
            public_url,
            steam_api_key,
            session_secret,
            database_path,
            frontend_dist_dir,
        }
    }

    pub fn is_https(&self) -> bool {
        self.public_url.starts_with("https://")
    }
}
