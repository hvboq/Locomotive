use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::response::sse::Event;
use tokio::sync::{mpsc, Mutex, RwLock, Semaphore};
use tokio::task::JoinSet;
use tokio_stream::wrappers::ReceiverStream;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::db::{now_unix_secs, CachedMetacritic, Db, CURRENT_OVERVIEW_VERSION};
use crate::models::{JobDoneEvent, JobStatusEvent, MetacriticItemEvent, MetacriticStatus};
use crate::steam::{SteamClient, StoreMetacriticFetch};

const MAX_JOB_APP_IDS: usize = 2000;
const JOB_TTL_SECS: u64 = 600;
const REQUEST_MIN_GAP_MS: u64 = 350;
const MAX_CONCURRENT_REQUESTS: usize = 2;
const MAX_RATE_LIMIT_RETRIES: usize = 2;

#[derive(Debug, Clone)]
pub struct PendingJob {
    pub id: String,
    pub app_ids: Vec<u32>,
    pub force_refresh: bool,
    pub created_at: Instant,
}

#[derive(Clone)]
pub struct MetacriticJobManager {
    jobs: Arc<RwLock<HashMap<String, PendingJob>>>,
    semaphore: Arc<Semaphore>,
    last_request: Arc<Mutex<Option<Instant>>>,
    cooldown_until: Arc<Mutex<Option<Instant>>>,
}

struct FetchedItem {
    app_id: u32,
    metacritic_score: Option<u8>,
    metacritic_url: Option<String>,
    genres: Vec<String>,
    release_date: Option<String>,
    short_description: Option<String>,
    is_free: Option<bool>,
    price_formatted: Option<String>,
    price_initial_formatted: Option<String>,
    price_final_cents: Option<i64>,
    discount_percent: Option<u8>,
    status: MetacriticStatus,
    cached: bool,
}

enum WorkerMessage {
    Status {
        state: String,
        message: String,
        retry_after_secs: Option<u64>,
    },
    Item(FetchedItem),
}

impl FetchedItem {
    fn from_cache(entry: &CachedMetacritic) -> Self {
        let status = if entry.metacritic_score.is_some() {
            MetacriticStatus::Loaded
        } else {
            MetacriticStatus::NoScore
        };
        Self {
            app_id: entry.app_id,
            metacritic_score: entry.metacritic_score,
            metacritic_url: entry.metacritic_url.clone(),
            genres: entry.genres.clone(),
            release_date: entry.release_date.clone(),
            short_description: entry.short_description.clone(),
            is_free: entry.is_free,
            price_formatted: entry.price_formatted.clone(),
            price_initial_formatted: entry.price_initial_formatted.clone(),
            price_final_cents: entry.price_final_cents,
            discount_percent: entry.discount_percent,
            status,
            cached: true,
        }
    }

    fn empty_with_status(app_id: u32, status: MetacriticStatus) -> Self {
        Self {
            app_id,
            metacritic_score: None,
            metacritic_url: None,
            genres: Vec::new(),
            release_date: None,
            short_description: None,
            is_free: None,
            price_formatted: None,
            price_initial_formatted: None,
            price_final_cents: None,
            discount_percent: None,
            status,
            cached: false,
        }
    }

    fn into_event(self, completed: usize, total: usize) -> MetacriticItemEvent {
        MetacriticItemEvent {
            app_id: self.app_id,
            metacritic_score: self.metacritic_score,
            metacritic_url: self.metacritic_url,
            genres: self.genres,
            release_date: self.release_date,
            short_description: self.short_description,
            is_free: self.is_free,
            price_formatted: self.price_formatted,
            price_initial_formatted: self.price_initial_formatted,
            price_final_cents: self.price_final_cents,
            discount_percent: self.discount_percent,
            status: self.status,
            cached: self.cached,
            completed,
            total,
        }
    }
}

impl MetacriticJobManager {
    pub fn new() -> Self {
        Self {
            jobs: Arc::new(RwLock::new(HashMap::new())),
            semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS)),
            last_request: Arc::new(Mutex::new(None)),
            cooldown_until: Arc::new(Mutex::new(None)),
        }
    }

    pub async fn create_job(&self, app_ids: Vec<u32>, force_refresh: bool) -> (String, usize) {
        let mut seen = HashSet::new();
        let mut deduped = Vec::new();
        for app_id in app_ids {
            if seen.insert(app_id) {
                deduped.push(app_id);
                if deduped.len() >= MAX_JOB_APP_IDS {
                    break;
                }
            }
        }

        let job_id = Uuid::new_v4().to_string();
        let total = deduped.len();
        let job = PendingJob {
            id: job_id.clone(),
            app_ids: deduped,
            force_refresh,
            created_at: Instant::now(),
        };

        let mut jobs = self.jobs.write().await;
        let now = Instant::now();
        jobs.retain(|_, existing| now.duration_since(existing.created_at).as_secs() < JOB_TTL_SECS);
        jobs.insert(job_id.clone(), job);

        (job_id, total)
    }

    pub async fn get_job(&self, job_id: &str) -> Option<PendingJob> {
        let jobs = self.jobs.read().await;
        jobs.get(job_id).cloned()
    }

    async fn record_cooldown(&self, wait_secs: u64) {
        let target = Instant::now() + Duration::from_secs(wait_secs);
        let mut guard = self.cooldown_until.lock().await;
        let should_update = match *guard {
            Some(existing) => target > existing,
            None => true,
        };
        if should_update {
            *guard = Some(target);
        }
    }

    async fn wait_rate_slot(&self, sse_tx: &mpsc::Sender<Result<Event, Infallible>>) -> bool {
        loop {
            let cooldown_target = { *self.cooldown_until.lock().await };
            let Some(target) = cooldown_target else {
                break;
            };
            let now = Instant::now();
            if target <= now {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(target - now) => {}
                _ = sse_tx.closed() => return false,
            }
        }

        let mut guard = self.last_request.lock().await;
        let min_gap = Duration::from_millis(REQUEST_MIN_GAP_MS);
        if let Some(prev) = *guard {
            let elapsed = prev.elapsed();
            if elapsed < min_gap {
                let wait = min_gap - elapsed;
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = sse_tx.closed() => return false,
                }
            }
        }
        *guard = Some(Instant::now());
        true
    }

    async fn fetch_single_app(
        &self,
        app_id: u32,
        force_refresh: bool,
        db: &Db,
        steam: &SteamClient,
        worker_tx: &mpsc::Sender<WorkerMessage>,
        sse_tx: &mpsc::Sender<Result<Event, Infallible>>,
    ) -> Option<FetchedItem> {
        if !force_refresh {
            if let Ok(fresh_cache) = db
                .get_cached_metacritic_batch(&[app_id], now_unix_secs())
                .await
            {
                if let Some(entry) = fresh_cache.get(&app_id) {
                    return Some(FetchedItem::from_cache(entry));
                }
            }
        }

        let mut attempt = 0usize;
        loop {
            if sse_tx.is_closed() {
                return None;
            }

            let permit = tokio::select! {
                res = self.semaphore.acquire() => match res {
                    Ok(permit) => permit,
                    Err(_) => return None,
                },
                _ = sse_tx.closed() => return None,
            };

            if !self.wait_rate_slot(sse_tx).await {
                return None;
            }

            let fetch_result = steam.fetch_app_metacritic(app_id).await;
            drop(permit);

            match fetch_result {
                Ok(StoreMetacriticFetch::RateLimited { retry_after_secs }) => {
                    if attempt < MAX_RATE_LIMIT_RETRIES {
                        attempt += 1;
                        let wait_secs = retry_after_secs.clamp(5, 30);
                        self.record_cooldown(wait_secs).await;

                        let _ = worker_tx
                            .send(WorkerMessage::Status {
                                state: "rate_limited".to_string(),
                                message: format!(
                                    "Steam Store API 요청 제한에 도달하여 {wait_secs}초 후 다시 시도합니다 ({attempt}/{MAX_RATE_LIMIT_RETRIES})..."
                                ),
                                retry_after_secs: Some(wait_secs),
                            })
                            .await;

                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
                            _ = sse_tx.closed() => return None,
                        }
                        continue;
                    }

                    return Some(FetchedItem::empty_with_status(
                        app_id,
                        MetacriticStatus::RateLimited,
                    ));
                }
                Ok(StoreMetacriticFetch::Found {
                    metacritic_score,
                    metacritic_url,
                    genres,
                    release_date,
                    short_description,
                    is_free,
                    price_formatted,
                    price_initial_formatted,
                    price_final_cents,
                    discount_percent,
                }) => {
                    let fetch_status = if metacritic_score.is_some() {
                        "ok"
                    } else {
                        "no_score"
                    };
                    let status = if metacritic_score.is_some() {
                        MetacriticStatus::Loaded
                    } else {
                        MetacriticStatus::NoScore
                    };

                    let cache_entry = CachedMetacritic {
                        app_id,
                        metacritic_score,
                        metacritic_url: metacritic_url.clone(),
                        genres: genres.clone(),
                        release_date: release_date.clone(),
                        short_description: short_description.clone(),
                        is_free,
                        price_formatted: price_formatted.clone(),
                        price_initial_formatted: price_initial_formatted.clone(),
                        price_final_cents,
                        discount_percent,
                        overview_version: CURRENT_OVERVIEW_VERSION,
                        fetch_status: fetch_status.to_string(),
                        fetched_at: now_unix_secs(),
                    };
                    if let Err(err) = db.upsert_metacritic(&cache_entry).await {
                        warn!("Failed to cache metacritic for app_id={app_id}: {:?}", err);
                    }

                    return Some(FetchedItem {
                        app_id,
                        metacritic_score,
                        metacritic_url,
                        genres,
                        release_date,
                        short_description,
                        is_free,
                        price_formatted,
                        price_initial_formatted,
                        price_final_cents,
                        discount_percent,
                        status,
                        cached: false,
                    });
                }
                Ok(StoreMetacriticFetch::NotFound) => {
                    let cache_entry = CachedMetacritic {
                        app_id,
                        metacritic_score: None,
                        metacritic_url: None,
                        genres: Vec::new(),
                        release_date: None,
                        short_description: None,
                        is_free: None,
                        price_formatted: None,
                        price_initial_formatted: None,
                        price_final_cents: None,
                        discount_percent: None,
                        overview_version: CURRENT_OVERVIEW_VERSION,
                        fetch_status: "not_found".to_string(),
                        fetched_at: now_unix_secs(),
                    };
                    if let Err(err) = db.upsert_metacritic(&cache_entry).await {
                        warn!("Failed to cache not_found for app_id={app_id}: {:?}", err);
                    }

                    return Some(FetchedItem::empty_with_status(
                        app_id,
                        MetacriticStatus::NoScore,
                    ));
                }
                Err(err) => {
                    warn!("Metacritic lookup failed for app_id={app_id}: {:?}", err);
                    return Some(FetchedItem::empty_with_status(
                        app_id,
                        MetacriticStatus::Error,
                    ));
                }
            }
        }
    }

    pub fn stream_job(
        &self,
        job: PendingJob,
        db: Db,
        steam: SteamClient,
    ) -> ReceiverStream<Result<Event, Infallible>> {
        let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(64);
        let manager = self.clone();

        tokio::spawn(async move {
            let total = job.app_ids.len();
            debug!(
                job_id = %job.id,
                total,
                force_refresh = job.force_refresh,
                "Starting metacritic job stream"
            );
            let mut completed = 0usize;
            let mut loaded = 0usize;
            let mut no_score = 0usize;
            let mut rate_limited = 0usize;
            let mut failed = 0usize;

            let now = now_unix_secs();
            let cached_map = if job.force_refresh {
                HashMap::new()
            } else {
                db.get_cached_metacritic_batch(&job.app_ids, now)
                    .await
                    .unwrap_or_default()
            };

            let mut uncached_ids = VecDeque::new();
            for &app_id in &job.app_ids {
                if tx.is_closed() {
                    return;
                }
                if let Some(entry) = cached_map.get(&app_id) {
                    completed += 1;
                    let item = FetchedItem::from_cache(entry);
                    match item.status {
                        MetacriticStatus::Loaded => loaded += 1,
                        MetacriticStatus::NoScore => no_score += 1,
                        MetacriticStatus::RateLimited => rate_limited += 1,
                        MetacriticStatus::Error => failed += 1,
                        MetacriticStatus::Pending => {}
                    }
                    let payload = item.into_event(completed, total);
                    if send_json_event(&tx, "item", &payload).await.is_err() {
                        return;
                    }
                } else {
                    uncached_ids.push_back(app_id);
                }
            }

            if !uncached_ids.is_empty() {
                let worker_count = MAX_CONCURRENT_REQUESTS.min(uncached_ids.len());
                let queue = Arc::new(Mutex::new(uncached_ids));
                let (worker_tx, mut worker_rx) = mpsc::channel::<WorkerMessage>(32);
                let mut workers = JoinSet::new();

                for _ in 0..worker_count {
                    let q = Arc::clone(&queue);
                    let mgr = manager.clone();
                    let db_clone = db.clone();
                    let steam_clone = steam.clone();
                    let wtx = worker_tx.clone();
                    let stx = tx.clone();
                    let force_refresh = job.force_refresh;

                    workers.spawn(async move {
                        loop {
                            if stx.is_closed() {
                                break;
                            }
                            let next_id = { q.lock().await.pop_front() };
                            let Some(app_id) = next_id else {
                                break;
                            };

                            let Some(item) = mgr
                                .fetch_single_app(
                                    app_id,
                                    force_refresh,
                                    &db_clone,
                                    &steam_clone,
                                    &wtx,
                                    &stx,
                                )
                                .await
                            else {
                                break;
                            };

                            if wtx.send(WorkerMessage::Item(item)).await.is_err() {
                                break;
                            }
                        }
                    });
                }
                drop(worker_tx);

                loop {
                    let msg = tokio::select! {
                        biased;
                        _ = tx.closed() => {
                            workers.abort_all();
                            return;
                        }
                        maybe_msg = worker_rx.recv() => maybe_msg,
                    };

                    let Some(msg) = msg else {
                        break;
                    };

                    match msg {
                        WorkerMessage::Status {
                            state,
                            message,
                            retry_after_secs,
                        } => {
                            let status_payload = JobStatusEvent {
                                state,
                                message,
                                retry_after_secs,
                                completed,
                                total,
                            };
                            if send_json_event(&tx, "status", &status_payload)
                                .await
                                .is_err()
                            {
                                workers.abort_all();
                                return;
                            }
                        }
                        WorkerMessage::Item(item) => {
                            completed += 1;
                            match item.status {
                                MetacriticStatus::Loaded => loaded += 1,
                                MetacriticStatus::NoScore => no_score += 1,
                                MetacriticStatus::RateLimited => rate_limited += 1,
                                MetacriticStatus::Error => failed += 1,
                                MetacriticStatus::Pending => {}
                            }
                            let payload = item.into_event(completed, total);
                            if send_json_event(&tx, "item", &payload).await.is_err() {
                                workers.abort_all();
                                return;
                            }
                        }
                    }
                }

                while workers.join_next().await.is_some() {}
            }

            if !tx.is_closed() {
                let done_payload = JobDoneEvent {
                    total,
                    loaded,
                    no_score,
                    rate_limited,
                    failed,
                };
                let _ = send_json_event(&tx, "done", &done_payload).await;
            }
        });

        ReceiverStream::new(rx)
    }
}

async fn send_json_event<T: serde::Serialize>(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    event_name: &str,
    payload: &T,
) -> Result<(), ()> {
    let json = serde_json::to_string(payload).map_err(|_| ())?;
    let event = Event::default().event(event_name).data(json);
    tx.send(Ok(event)).await.map_err(|_| ())
}
