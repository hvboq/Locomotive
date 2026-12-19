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
use crate::models::{
    JobDoneEvent, JobStatusEvent, MetacriticItemEvent, MetacriticStatus, Platforms,
};
use crate::steam::{SteamClient, SteamReviewSummary, StoreMetacriticFetch};

const MAX_JOB_APP_IDS: usize = 2000;
const JOB_TTL_SECS: u64 = 600;
const MAX_PENDING_JOBS: usize = 100;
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
    platforms: Option<Platforms>,
    steam_review_percent: Option<u8>,
    steam_review_count: Option<u32>,
    steam_review_label: Option<String>,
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
            platforms: entry.platforms,
            steam_review_percent: entry.steam_review_percent,
            steam_review_count: entry.steam_review_count,
            steam_review_label: entry.steam_review_label.clone(),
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
            platforms: None,
            steam_review_percent: None,
            steam_review_count: None,
            steam_review_label: None,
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
            platforms: self.platforms,
            steam_review_percent: self.steam_review_percent,
            steam_review_count: self.steam_review_count,
            steam_review_label: self.steam_review_label,
            status: self.status,
            cached: self.cached,
            completed,
            total,
        }
    }
}

struct WorkerContext {
    force_refresh: bool,
    reviews: Arc<HashMap<u32, SteamReviewSummary>>,
    db: Db,
    steam: SteamClient,
    worker_tx: mpsc::Sender<WorkerMessage>,
    sse_tx: mpsc::Sender<Result<Event, Infallible>>,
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
        // Cap pending jobs: evict the oldest until there is room, then insert.
        while jobs.len() >= MAX_PENDING_JOBS {
            let oldest_id = jobs
                .iter()
                .min_by_key(|(_, job)| job.created_at)
                .map(|(id, _)| id.clone())
                .expect("job map is non-empty when at capacity");
            jobs.remove(&oldest_id);
        }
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

    async fn fetch_single_app(&self, app_id: u32, ctx: &WorkerContext) -> Option<FetchedItem> {
        let review_opt = ctx.reviews.get(&app_id);
        let force_refresh = ctx.force_refresh;
        let db = &ctx.db;
        let steam = &ctx.steam;
        let worker_tx = &ctx.worker_tx;
        let sse_tx = &ctx.sse_tx;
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
                    platforms,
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

                    let steam_review_percent = review_opt.map(|r| r.percent_positive);
                    let steam_review_count = review_opt.map(|r| r.review_count);
                    let steam_review_label = review_opt.map(|r| r.review_score_label.clone());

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
                        platforms,
                        steam_review_percent,
                        steam_review_count,
                        steam_review_label: steam_review_label.clone(),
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
                        platforms,
                        steam_review_percent,
                        steam_review_count,
                        steam_review_label,
                        status,
                        cached: false,
                    });
                }
                Ok(StoreMetacriticFetch::NotFound) => {
                    let steam_review_percent = review_opt.map(|r| r.percent_positive);
                    let steam_review_count = review_opt.map(|r| r.review_count);
                    let steam_review_label = review_opt.map(|r| r.review_score_label.clone());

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
                        platforms: None,
                        steam_review_percent,
                        steam_review_count,
                        steam_review_label: steam_review_label.clone(),
                        overview_version: CURRENT_OVERVIEW_VERSION,
                        fetch_status: "not_found".to_string(),
                        fetched_at: now_unix_secs(),
                    };
                    if let Err(err) = db.upsert_metacritic(&cache_entry).await {
                        warn!("Failed to cache not_found for app_id={app_id}: {:?}", err);
                    }

                    return Some(FetchedItem {
                        steam_review_percent,
                        steam_review_count,
                        steam_review_label,
                        ..FetchedItem::empty_with_status(app_id, MetacriticStatus::NoScore)
                    });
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
                let uncached_slice: Vec<u32> = uncached_ids.iter().copied().collect();
                let reviews_map = tokio::select! {
                    biased;
                    _ = tx.closed() => return,
                    map = steam.fetch_steam_reviews_batch(&uncached_slice) => Arc::new(map),
                };

                let worker_count = MAX_CONCURRENT_REQUESTS.min(uncached_ids.len());
                let queue = Arc::new(Mutex::new(uncached_ids));
                let (worker_tx, mut worker_rx) = mpsc::channel::<WorkerMessage>(32);
                let mut workers = JoinSet::new();

                for _ in 0..worker_count {
                    let q = Arc::clone(&queue);
                    let mgr = manager.clone();
                    let ctx = WorkerContext {
                        force_refresh: job.force_refresh,
                        reviews: Arc::clone(&reviews_map),
                        db: db.clone(),
                        steam: steam.clone(),
                        worker_tx: worker_tx.clone(),
                        sse_tx: tx.clone(),
                    };

                    workers.spawn(async move {
                        loop {
                            if ctx.sse_tx.is_closed() {
                                break;
                            }
                            let next_id = { q.lock().await.pop_front() };
                            let Some(app_id) = next_id else {
                                break;
                            };

                            let Some(item) = mgr.fetch_single_app(app_id, &ctx).await else {
                                break;
                            };

                            if ctx.worker_tx.send(WorkerMessage::Item(item)).await.is_err() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn create_job_dedups_app_ids_preserving_order() {
        let manager = MetacriticJobManager::new();

        let (job_id, total) = manager.create_job(vec![7, 3, 7, 9, 3, 11], false).await;
        assert_eq!(total, 4);
        let job = manager.get_job(&job_id).await.expect("job stored");
        assert_eq!(job.app_ids, vec![7, 3, 9, 11]);
        assert!(!job.force_refresh);

        let (empty_id, empty_total) = manager.create_job(Vec::new(), true).await;
        assert_eq!(empty_total, 0);
        let empty_job = manager.get_job(&empty_id).await.expect("empty job stored");
        assert!(empty_job.app_ids.is_empty());
        assert!(empty_job.force_refresh);
    }

    #[tokio::test]
    async fn create_job_evicts_oldest_job_when_pending_full() {
        let manager = MetacriticJobManager::new();
        let mut job_ids = Vec::new();
        for i in 0..MAX_PENDING_JOBS {
            // Distinct created_at values so eviction order is deterministic.
            tokio::time::sleep(Duration::from_millis(1)).await;
            let (id, _) = manager.create_job(vec![i as u32], false).await;
            job_ids.push(id);
        }

        // The map sits exactly at capacity right before the overflow insert.
        for id in &job_ids {
            assert!(manager.get_job(id).await.is_some());
        }

        let (overflow_id, _) = manager.create_job(vec![u32::MAX], false).await;
        assert!(
            manager.get_job(&job_ids[0]).await.is_none(),
            "oldest job should be evicted"
        );
        assert!(
            manager.get_job(&job_ids[1]).await.is_some(),
            "second-oldest job should remain"
        );
        let mid = job_ids.len() / 2;
        assert!(manager.get_job(&job_ids[mid]).await.is_some());
        assert!(manager
            .get_job(&job_ids[MAX_PENDING_JOBS - 1])
            .await
            .is_some());
        assert!(manager.get_job(&overflow_id).await.is_some());
    }
}
