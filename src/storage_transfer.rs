//! 파일 조각 전송 진행 상태(v8).
//!
//! - 지갑(사용자 PC): 암호화 → 조각 준비 → deal의 replica 3곳에 올리기, 그리고 복원.
//! - 제공자: 맡았는데 없는 파일(교체·업로드 누락)을 다른 replica에서 받아 오는 자동 복구.
//!
//! 네트워크 요청은 코어 루프가 `poll`로 꺼내 보내고, 응답은 `on_response`로 돌려받는다.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ieum_storage::crypt::MasterKey;
use ieum_storage::store::ChunkStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::network::{StorageChunkRequest, StorageChunkResponse};
use crate::storage_market::{StorageDeal, StorageState};

/// 업로드는 replica마다 2개, 내려받기는 4개까지 동시에 보낸다.
const UPLOAD_INFLIGHT: usize = 2;
const DOWNLOAD_INFLIGHT: usize = 4;
/// 한 상대에게 이만큼 연속 실패하면 그 상대는 포기한다(실패 뒤 10초씩 쉬므로 약 5분).
const MAX_FAILURES: u32 = 30;
/// 막 확정된 계약은 제공자가 아직 모를 수 있어 실패하면 잠시 쉬었다 다시 보낸다.
const RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(10);
/// 업로드는 계약 직후 지갑이 보낸다. 이 시간이 지나도 없으면 제공자가 직접 받아 온다.
pub const REPAIR_AFTER_SECONDS: u64 = 30 * 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobKind {
    Upload,
    Restore { target_dir: PathBuf, key: MasterKey },
    Repair,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobState {
    Running,
    Done(String),
    Failed(String),
}

#[derive(Clone, Debug, Default)]
struct Target {
    address: String,
    done: BTreeSet<u64>,
    inflight: BTreeSet<u64>,
    failures: u32,
    failed: bool,
    last_error: Option<String>,
    retry_at: Option<std::time::Instant>,
}

impl Target {
    fn resting(&self, now: std::time::Instant) -> bool {
        self.retry_at.is_some_and(|at| now < at)
    }
}

#[derive(Clone, Debug)]
struct Job {
    kind: JobKind,
    root: String,
    size: u64,
    chunk_count: u64,
    /// 업로드: 받을 replica들. 내려받기: 보낼 수 있는 replica들.
    targets: Vec<Target>,
    /// 내려받기에서 이미 받은/요청 중인 조각.
    done: BTreeSet<u64>,
    inflight: BTreeSet<u64>,
    state: JobState,
}

struct Inflight {
    job: String,
    target: usize,
    index: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalFile {
    pub name: String,
    pub plain_size: u64,
    pub size_bytes: u64,
    pub prepared_at: u64,
}

#[derive(Clone, Debug)]
enum Prepare {
    Running,
    Done { root: String, size_bytes: u64 },
    Failed(String),
}

pub struct StorageTransfer {
    outbox_dir: PathBuf,
    provider_dir: Option<PathBuf>,
    jobs: BTreeMap<String, Job>,
    inflight: HashMap<u64, Inflight>,
    prepares: BTreeMap<String, Prepare>,
    next_id: u64,
}

pub type SharedTransfer = Arc<Mutex<StorageTransfer>>;

impl std::fmt::Debug for StorageTransfer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StorageTransfer")
            .field("jobs", &self.jobs.len())
            .field("inflight", &self.inflight.len())
            .finish()
    }
}

fn job_key(kind: &JobKind, root: &str) -> String {
    let prefix = match kind {
        JobKind::Upload => "upload",
        JobKind::Restore { .. } => "restore",
        JobKind::Repair => "repair",
    };
    format!("{prefix}:{root}")
}

impl StorageTransfer {
    /// `outbox_dir`: 지갑 쪽 암호화 조각 보관 폴더. `provider_dir`: 제공자 보관 폴더(복구용).
    pub fn new(outbox_dir: PathBuf, provider_dir: Option<PathBuf>) -> Self {
        Self {
            outbox_dir,
            provider_dir,
            jobs: BTreeMap::new(),
            inflight: HashMap::new(),
            prepares: BTreeMap::new(),
            next_id: 1,
        }
    }

    fn outbox(&self) -> Result<ChunkStore, String> {
        ChunkStore::open(self.outbox_dir.join("chunks"), u64::MAX)
    }

    fn restore_store(&self) -> Result<ChunkStore, String> {
        ChunkStore::open(self.outbox_dir.join("restore"), u64::MAX)
    }

    fn index_path(&self) -> PathBuf {
        self.outbox_dir.join("index.json")
    }

    pub fn local_files(&self) -> BTreeMap<String, LocalFile> {
        std::fs::read(self.index_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save_local_file(&self, root: &str, file: LocalFile) -> Result<(), String> {
        let mut files = self.local_files();
        files.insert(root.to_string(), file);
        let json = serde_json::to_vec_pretty(&files).map_err(|e| e.to_string())?;
        let temp = self.index_path().with_extension("json.tmp");
        std::fs::write(&temp, json).map_err(|e| format!("목록 저장 실패: {e}"))?;
        std::fs::rename(temp, self.index_path()).map_err(|e| format!("목록 저장 실패: {e}"))
    }

    /// 파일을 암호화해 조각으로 준비한다. 큰 파일도 RPC를 막지 않도록 별도 스레드에서 한다.
    pub fn start_prepare(
        shared: &SharedTransfer,
        source: PathBuf,
        key: MasterKey,
    ) -> Result<String, String> {
        if !source.is_absolute() || !source.is_file() {
            return Err("올릴 파일은 절대 경로의 일반 파일이어야 합니다.".into());
        }
        let name = source
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file.bin")
            .to_string();
        let mut nonce = [0u8; 8];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut nonce);
        let ticket = hex::encode(nonce);
        let outbox_dir = {
            let mut guard = shared
                .lock()
                .map_err(|_| "전송 상태 잠금 실패".to_string())?;
            guard.prepares.insert(ticket.clone(), Prepare::Running);
            guard.outbox_dir.clone()
        };
        let shared = Arc::clone(shared);
        let thread_ticket = ticket.clone();
        std::thread::spawn(move || {
            let result = prepare_file(&outbox_dir, &source, &key, &name);
            if let Ok(mut guard) = shared.lock() {
                let state = match result {
                    Ok((root, size_bytes, plain_size)) => {
                        let saved = guard.save_local_file(
                            &root,
                            LocalFile {
                                name,
                                plain_size,
                                size_bytes,
                                prepared_at: std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_secs())
                                    .unwrap_or(0),
                            },
                        );
                        match saved {
                            Ok(()) => Prepare::Done { root, size_bytes },
                            Err(error) => Prepare::Failed(error),
                        }
                    }
                    Err(error) => Prepare::Failed(error),
                };
                guard.prepares.insert(thread_ticket, state);
            }
        });
        Ok(ticket)
    }

    pub fn prepare_status(&self, ticket: &str) -> Option<Value> {
        Some(match self.prepares.get(ticket)? {
            Prepare::Running => json!({"state": "running"}),
            Prepare::Done { root, size_bytes } => json!({
                "state": "done",
                "root": root,
                "sizeBytes": size_bytes,
                "priceWeiPerDay": crate::storage_market::deal_price(*size_bytes, 1).map(|v| v.to_string()),
            }),
            Prepare::Failed(error) => json!({"state": "failed", "error": error}),
        })
    }

    pub fn start_upload(&mut self, deal: &StorageDeal) -> Result<(), String> {
        if !self.outbox()?.has(&deal.merkle_root) {
            return Err("이 PC에 준비된 조각이 없습니다. 먼저 파일을 준비하세요.".into());
        }
        self.insert_job(JobKind::Upload, deal)
    }

    pub fn start_restore(
        &mut self,
        deal: &StorageDeal,
        target_dir: PathBuf,
        key: MasterKey,
    ) -> Result<(), String> {
        if !target_dir.is_absolute() || !target_dir.is_dir() {
            return Err("복원 폴더는 존재하는 절대 경로여야 합니다.".into());
        }
        self.insert_job(JobKind::Restore { target_dir, key }, deal)
    }

    pub fn start_repair(&mut self, deal: &StorageDeal, me: &str) -> Result<(), String> {
        if self.provider_dir.is_none() {
            return Err("제공자 모드가 아닙니다.".into());
        }
        let mut sources = deal.clone();
        sources.replicas.retain(|replica| replica != me);
        self.insert_job(JobKind::Repair, &sources)
    }

    pub fn has_running(&self, kind: &JobKind, root: &str) -> bool {
        self.jobs
            .get(&job_key(kind, root))
            .is_some_and(|job| job.state == JobState::Running)
    }

    fn insert_job(&mut self, kind: JobKind, deal: &StorageDeal) -> Result<(), String> {
        let key = job_key(&kind, &deal.merkle_root);
        if self.has_running(&kind, &deal.merkle_root) {
            return Ok(());
        }
        if deal.replicas.is_empty() {
            return Err("보낼/받을 replica가 없습니다.".into());
        }
        self.inflight.retain(|_, flight| flight.job != key);
        self.jobs.insert(
            key,
            Job {
                kind,
                root: deal.merkle_root.clone(),
                size: deal.size_bytes,
                chunk_count: deal.chunk_count,
                targets: deal
                    .replicas
                    .iter()
                    .map(|address| Target {
                        address: address.clone(),
                        ..Target::default()
                    })
                    .collect(),
                done: BTreeSet::new(),
                inflight: BTreeSet::new(),
                state: JobState::Running,
            },
        );
        Ok(())
    }

    /// 보낼 요청을 만든다. `peers`는 체인의 (지갑 주소 → PeerId)다.
    pub fn poll(
        &mut self,
        peers: &HashMap<String, String>,
    ) -> Vec<(u64, String, StorageChunkRequest)> {
        let mut requests = Vec::new();
        let outbox = self.outbox().ok();
        let keys: Vec<String> = self.jobs.keys().cloned().collect();
        for key in keys {
            let mut job = self.jobs.remove(&key).expect("키 목록에서 꺼냄");
            if job.state == JobState::Running {
                match job.kind {
                    JobKind::Upload => {
                        self.poll_upload(&key, &mut job, peers, outbox.as_ref(), &mut requests)
                    }
                    _ => self.poll_download(&key, &mut job, peers, &mut requests),
                }
            }
            self.jobs.insert(key, job);
        }
        requests
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn poll_upload(
        &mut self,
        key: &str,
        job: &mut Job,
        peers: &HashMap<String, String>,
        outbox: Option<&ChunkStore>,
        requests: &mut Vec<(u64, String, StorageChunkRequest)>,
    ) {
        let Some(outbox) = outbox else {
            return;
        };
        let now = std::time::Instant::now();
        for target_index in 0..job.targets.len() {
            if job.targets[target_index].resting(now) {
                continue;
            }
            let Some(peer) = peers.get(&job.targets[target_index].address).cloned() else {
                job.targets[target_index].last_error =
                    Some("PeerId를 아직 모릅니다(노드 연결 대기).".into());
                continue;
            };
            loop {
                let target = &job.targets[target_index];
                if target.failed || target.inflight.len() >= UPLOAD_INFLIGHT {
                    break;
                }
                let Some(index) = (0..job.chunk_count)
                    .find(|i| !target.done.contains(i) && !target.inflight.contains(i))
                else {
                    break;
                };
                let (data, siblings) = match outbox.chunk_with_proof(&job.root, index) {
                    Ok(value) => value,
                    Err(error) => {
                        job.state = JobState::Failed(error);
                        return;
                    }
                };
                let id = self.next_id();
                job.targets[target_index].inflight.insert(index);
                self.inflight.insert(
                    id,
                    Inflight {
                        job: key.to_string(),
                        target: target_index,
                        index,
                    },
                );
                requests.push((
                    id,
                    peer.clone(),
                    StorageChunkRequest::Put {
                        root_hex: job.root.clone(),
                        size_bytes: job.size,
                        index,
                        data,
                        siblings,
                    },
                ));
            }
        }
    }

    fn poll_download(
        &mut self,
        key: &str,
        job: &mut Job,
        peers: &HashMap<String, String>,
        requests: &mut Vec<(u64, String, StorageChunkRequest)>,
    ) {
        let now = std::time::Instant::now();
        if job.targets.iter().all(|target| target.failed) {
            job.state = JobState::Failed("모든 replica에서 받지 못했습니다.".into());
            return;
        }
        let usable: Vec<usize> = (0..job.targets.len())
            .filter(|&i| {
                let target = &job.targets[i];
                !target.failed && !target.resting(now) && peers.contains_key(&target.address)
            })
            .collect();
        if usable.is_empty() {
            return;
        }
        while job.inflight.len() < DOWNLOAD_INFLIGHT {
            let Some(index) =
                (0..job.chunk_count).find(|i| !job.done.contains(i) && !job.inflight.contains(i))
            else {
                break;
            };
            // 실패가 적은 replica를 고르고, 같으면 조각 번호로 돌려 가며 나눈다.
            let target = *usable
                .iter()
                .min_by_key(|&&i| {
                    (
                        job.targets[i].failures,
                        (i as u64 + index) % usable.len() as u64,
                    )
                })
                .expect("비어 있지 않음");
            let id = self.next_id();
            job.inflight.insert(index);
            self.inflight.insert(
                id,
                Inflight {
                    job: key.to_string(),
                    target,
                    index,
                },
            );
            requests.push((
                id,
                peers[&job.targets[target].address].clone(),
                StorageChunkRequest::Get {
                    root_hex: job.root.clone(),
                    index,
                },
            ));
        }
    }

    /// 응답을 반영한다. 끝난 작업이 있으면 그 설명을 돌려준다(로그용).
    pub fn on_response(
        &mut self,
        request_id: u64,
        result: Result<StorageChunkResponse, String>,
    ) -> Option<String> {
        let flight = self.inflight.remove(&request_id)?;
        let mut job = self.jobs.remove(&flight.job)?;
        let finished = match job.kind {
            JobKind::Upload => Self::upload_response(&mut job, &flight, result),
            _ => self.download_response(&mut job, &flight, result),
        };
        self.jobs.insert(flight.job, job);
        finished
    }

    fn upload_response(
        job: &mut Job,
        flight: &Inflight,
        result: Result<StorageChunkResponse, String>,
    ) -> Option<String> {
        let chunk_count = job.chunk_count;
        let target = job.targets.get_mut(flight.target)?;
        target.inflight.remove(&flight.index);
        match result {
            Ok(StorageChunkResponse::Stored { complete }) => {
                target.done.insert(flight.index);
                target.failures = 0;
                target.retry_at = None;
                if complete {
                    target.done = (0..chunk_count).collect();
                }
            }
            Ok(StorageChunkResponse::Error(error)) | Err(error) => fail_target(target, error),
            Ok(StorageChunkResponse::Chunk { .. }) => fail_target(target, "엉뚱한 응답".into()),
        }
        let complete = |t: &Target| t.done.len() as u64 >= chunk_count;
        if job.targets.iter().all(|t| complete(t) || t.failed) {
            let ok = job.targets.iter().filter(|t| complete(t)).count();
            job.state = if ok == 0 {
                JobState::Failed("모든 replica에 올리지 못했습니다.".into())
            } else {
                // 실패한 replica는 제공자 자동 복구가 다른 replica에서 받아 간다.
                JobState::Done(format!("{ok}/{} replica에 올림", job.targets.len()))
            };
            return Some(format!("[파일 올리기] {} {:?}", job.root, job.state));
        }
        None
    }

    fn download_response(
        &mut self,
        job: &mut Job,
        flight: &Inflight,
        result: Result<StorageChunkResponse, String>,
    ) -> Option<String> {
        job.inflight.remove(&flight.index);
        let store = match job.kind {
            JobKind::Repair => ChunkStore::open(self.provider_dir.clone()?, u64::MAX),
            _ => self.restore_store(),
        };
        let received = match (result, store) {
            (_, Err(error)) => Err(error),
            (Ok(StorageChunkResponse::Chunk { data, siblings }), Ok(store)) => store
                .receive_chunk(&job.root, job.size, flight.index, &data, &siblings)
                .map(|complete| (store, complete)),
            (Ok(StorageChunkResponse::Error(error)) | Err(error), _) => Err(error),
            (Ok(_), _) => Err("엉뚱한 응답".into()),
        };
        match received {
            Ok((store, complete)) => {
                job.done.insert(flight.index);
                if let Some(target) = job.targets.get_mut(flight.target) {
                    target.failures = 0;
                    target.retry_at = None;
                }
                if complete {
                    job.state = match &job.kind {
                        JobKind::Restore { target_dir, key } => {
                            match finish_restore(
                                &store,
                                &self.outbox_dir,
                                &job.root,
                                target_dir,
                                key,
                            ) {
                                Ok(path) => JobState::Done(path.display().to_string()),
                                Err(error) => JobState::Failed(error),
                            }
                        }
                        _ => JobState::Done("복구 완료".into()),
                    };
                    return Some(format!("[파일 받기] {} {:?}", job.root, job.state));
                }
            }
            Err(error) => {
                if let Some(target) = job.targets.get_mut(flight.target) {
                    fail_target(target, error);
                }
            }
        }
        None
    }

    pub fn status(&self) -> Value {
        let jobs: Vec<Value> = self
            .jobs
            .iter()
            .map(|(key, job)| {
                let (state, detail) = match &job.state {
                    JobState::Running => ("running", None),
                    JobState::Done(detail) => ("done", Some(detail.clone())),
                    JobState::Failed(detail) => ("failed", Some(detail.clone())),
                };
                json!({
                    "id": key,
                    "root": job.root,
                    "chunkCount": job.chunk_count,
                    "received": job.done.len(),
                    "state": state,
                    "detail": detail,
                    "replicas": job.targets.iter().map(|t| json!({
                        "address": t.address,
                        "done": t.done.len(),
                        "failed": t.failed,
                        "lastError": t.last_error,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({ "jobs": jobs })
    }

    /// 지갑 쪽에 준비해 둔 조각을 지운다(모든 replica에 올라간 뒤 공간 확보용).
    pub fn forget_local(&mut self, root: &str) -> Result<(), String> {
        if self.has_running(&JobKind::Upload, root) {
            return Err("올리는 중인 파일입니다.".into());
        }
        self.outbox()?.remove(root)
    }
}

#[cfg(test)]
impl StorageTransfer {
    /// 시험용: 쉬는 중인 상대를 바로 깨운다. 깨운 상대가 있으면 true.
    fn wake_all(&mut self) -> bool {
        let mut woke = false;
        for job in self.jobs.values_mut() {
            for target in &mut job.targets {
                woke |= target.retry_at.take().is_some() && !target.failed;
            }
        }
        woke
    }
}

fn fail_target(target: &mut Target, error: String) {
    target.failures += 1;
    target.retry_at = Some(std::time::Instant::now() + RETRY_DELAY);
    target.last_error = Some(error);
    if target.failures >= MAX_FAILURES {
        target.failed = true;
    }
}

fn prepare_file(
    outbox_dir: &Path,
    source: &Path,
    key: &MasterKey,
    name: &str,
) -> Result<(String, u64, u64), String> {
    std::fs::create_dir_all(outbox_dir).map_err(|e| format!("준비 폴더 생성 실패: {e}"))?;
    let plain_size = std::fs::metadata(source).map_err(|e| e.to_string())?.len();
    let mut nonce = [0u8; 8];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut nonce);
    let sealed = outbox_dir.join(format!(".sealed-{}.tmp", hex::encode(nonce)));
    let result = ieum_storage::crypt::encrypt_file(key, source, &sealed, name)
        .and_then(|_| ChunkStore::open(outbox_dir.join("chunks"), u64::MAX)?.import(&sealed));
    let _ = std::fs::remove_file(&sealed);
    let manifest = result?;
    Ok((manifest.root_hex, manifest.size_bytes, plain_size))
}

fn finish_restore(
    store: &ChunkStore,
    outbox_dir: &Path,
    root: &str,
    target_dir: &Path,
    key: &MasterKey,
) -> Result<PathBuf, String> {
    let sealed = outbox_dir.join(format!(".restore-{root}.tmp"));
    let plain = target_dir.join(format!(".ieum-restore-{root}.part"));
    let result = store
        .export(root, &sealed)
        .and_then(|_| ieum_storage::crypt::decrypt_file(key, &sealed, &plain));
    let _ = std::fs::remove_file(&sealed);
    let _ = store.remove(root);
    let name = match result {
        Ok(name) => name,
        Err(error) => {
            let _ = std::fs::remove_file(&plain);
            return Err(error);
        }
    };
    // 이름에 경로가 섞여 있어도 복원 폴더 밖으로 나가지 않게 마지막 부분만 쓴다.
    let base = Path::new(&name)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.starts_with('.'))
        .unwrap_or("restored.bin")
        .to_string();
    let mut target = target_dir.join(&base);
    let mut copy = 1;
    while target.exists() {
        target = target_dir.join(format!("{copy} {base}"));
        copy += 1;
    }
    std::fs::rename(&plain, &target).map_err(|e| format!("복원 파일 저장 실패: {e}"))?;
    Ok(target)
}

/// 제공자 쪽 할 일: 받아도 되는 root 목록과, 30분이 지나도 없는 파일(복구 대상).
pub fn provider_duties<'a>(
    state: &'a StorageState,
    me: &str,
    now: u64,
    has: impl Fn(&str) -> bool,
) -> (HashMap<String, u64>, Vec<&'a StorageDeal>) {
    let mut accept = HashMap::new();
    let mut missing = Vec::new();
    for deal in state.deals.values() {
        let Some(slot) = deal.replicas.iter().position(|r| r == me) else {
            continue;
        };
        if now >= deal.end_at {
            continue;
        }
        accept.insert(deal.merkle_root.clone(), deal.size_bytes);
        let assigned_at = deal
            .assigned_epochs
            .get(slot)
            .map(|epoch| epoch * crate::node_emission::REWARD_EPOCH_SECONDS)
            .unwrap_or(deal.start_at)
            .max(deal.start_at);
        if !has(&deal.merkle_root) && now >= assigned_at + REPAIR_AFTER_SECONDS {
            missing.push(deal);
        }
    }
    (accept, missing)
}

/// 보관 중이지만 더는 맡지 않은 파일. 계약이 없어졌거나 끝나고 환불 유예(2일)까지 지난 것만 고른다.
pub fn provider_stale(state: &StorageState, me: &str, now: u64, stored: &[String]) -> Vec<String> {
    stored
        .iter()
        .filter(|root| {
            !state.deals.values().any(|deal| {
                &&deal.merkle_root == root
                    && deal.replicas.iter().any(|r| r == me)
                    && now < deal.end_at + crate::storage_market::REFUND_GRACE_SECONDS
            })
        })
        .cloned()
        .collect()
}

pub fn parse_master_key(value: &str) -> Result<MasterKey, String> {
    let bytes = hex::decode(value.trim_start_matches("0x"))
        .map_err(|_| "키는 hex여야 합니다.".to_string())?;
    bytes
        .try_into()
        .map_err(|_| "키는 32바이트여야 합니다.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ieum-transfer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn deal_for(root: &str, size: u64, replicas: &[&str]) -> StorageDeal {
        StorageDeal {
            owner: "0xowner".into(),
            merkle_root: root.into(),
            size_bytes: size,
            chunk_count: ieum_storage::challenge::chunk_count_for(size).unwrap(),
            replicas: replicas.iter().map(|r| r.to_string()).collect(),
            start_at: 0,
            end_at: 10 * 86_400,
            price_per_gib_day: 0,
            escrow: 0,
            assigned_epochs: Vec::new(),
            last_paid: Vec::new(),
        }
    }

    /// 요청을 제공자 보관소에 직접 전달하는 가짜 네트워크.
    fn deliver(
        transfer: &mut StorageTransfer,
        providers: &HashMap<String, (ChunkStore, bool)>,
        peers: &HashMap<String, String>,
    ) -> Vec<String> {
        let mut finished = Vec::new();
        for _ in 0..500 {
            let requests = transfer.poll(peers);
            if requests.is_empty() {
                if transfer.wake_all() {
                    continue;
                }
                break;
            }
            for (id, peer, request) in requests {
                let (store, online) = &providers[&peer];
                let response = if !online {
                    Err("연결 실패".to_string())
                } else {
                    Ok(match request {
                        StorageChunkRequest::Put {
                            root_hex,
                            size_bytes,
                            index,
                            data,
                            siblings,
                        } => store
                            .receive_chunk(&root_hex, size_bytes, index, &data, &siblings)
                            .map(|complete| StorageChunkResponse::Stored { complete })
                            .unwrap_or_else(StorageChunkResponse::Error),
                        StorageChunkRequest::Get { root_hex, index } => store
                            .chunk_with_proof(&root_hex, index)
                            .map(|(data, siblings)| StorageChunkResponse::Chunk { data, siblings })
                            .unwrap_or_else(StorageChunkResponse::Error),
                    })
                };
                finished.extend(transfer.on_response(id, response));
            }
        }
        finished
    }

    #[test]
    fn prepare_upload_repair_and_restore_roundtrip() {
        let dir = temp_dir("roundtrip");
        let source = dir.join("가족 사진.jpg");
        let data: Vec<u8> = (0..(ieum_storage::CHUNK_SIZE * 2 + 333))
            .map(|i| (i % 241) as u8)
            .collect();
        std::fs::write(&source, &data).unwrap();
        let key = [7u8; 32];

        let shared: SharedTransfer =
            Arc::new(Mutex::new(StorageTransfer::new(dir.join("wallet"), None)));
        let ticket = StorageTransfer::start_prepare(&shared, source.clone(), key).unwrap();
        let (root, size) = loop {
            let status = shared.lock().unwrap().prepare_status(&ticket).unwrap();
            match status["state"].as_str().unwrap() {
                "running" => std::thread::sleep(std::time::Duration::from_millis(20)),
                "done" => {
                    break (
                        status["root"].as_str().unwrap().to_string(),
                        status["sizeBytes"].as_u64().unwrap(),
                    );
                }
                _ => panic!("{status}"),
            }
        };
        assert_eq!(
            shared.lock().unwrap().local_files()[&root].name,
            "가족 사진.jpg"
        );

        let mut providers = HashMap::new();
        let mut peers = HashMap::new();
        for (address, online) in [("0xa", true), ("0xb", true), ("0xc", false)] {
            let store = ChunkStore::open(dir.join(address), u64::MAX).unwrap();
            providers.insert(format!("peer-{address}"), (store, online));
            peers.insert(address.to_string(), format!("peer-{address}"));
        }
        let deal = deal_for(&root, size, &["0xa", "0xb", "0xc"]);
        let mut transfer = shared.lock().unwrap();
        transfer.start_upload(&deal).unwrap();
        let finished = deliver(&mut transfer, &providers, &peers);
        assert_eq!(finished.len(), 1, "{finished:?}");
        assert!(finished[0].contains("2/3"));
        assert!(providers["peer-0xa"].0.has(&root) && providers["peer-0xb"].0.has(&root));
        assert!(!providers["peer-0xc"].0.has(&root));

        // 0xc가 돌아와 다른 replica에서 받아 간다.
        let mut state = StorageState::default();
        state.deals.insert("d1".into(), deal.clone());
        let (accept, missing) = provider_duties(&state, "0xc", REPAIR_AFTER_SECONDS, |r| {
            providers["peer-0xc"].0.has(r)
        });
        assert_eq!(accept.get(&root), Some(&size));
        assert_eq!(missing.len(), 1);
        let mut repair = StorageTransfer::new(dir.join("unused"), Some(dir.join("0xc")));
        repair.start_repair(missing[0], "0xc").unwrap();
        let finished = deliver(&mut repair, &providers, &peers);
        assert!(finished[0].contains("복구 완료"), "{finished:?}");
        providers["peer-0xc"].0.self_check(&root).unwrap();

        // 복원: 원래 이름과 내용이 돌아오고, 같은 이름이 있으면 번호를 붙인다.
        let restore_dir = dir.join("restore");
        std::fs::create_dir_all(&restore_dir).unwrap();
        std::fs::write(restore_dir.join("가족 사진.jpg"), b"old").unwrap();
        transfer
            .start_restore(&deal, restore_dir.clone(), key)
            .unwrap();
        let finished = deliver(&mut transfer, &providers, &peers);
        assert!(finished[0].contains("1 가족 사진.jpg"), "{finished:?}");
        assert_eq!(
            std::fs::read(restore_dir.join("1 가족 사진.jpg")).unwrap(),
            data
        );

        // 틀린 키로는 복원되지 않는다.
        transfer
            .start_restore(&deal, restore_dir.clone(), [1u8; 32])
            .unwrap();
        let finished = deliver(&mut transfer, &providers, &peers);
        assert!(finished[0].contains("Failed"), "{finished:?}");
    }

    #[test]
    fn provider_duties_skip_ended_deals_and_wait_before_repair() {
        let mut state = StorageState::default();
        let root = "ab".repeat(32);
        state
            .deals
            .insert("d1".into(), deal_for(&root, 10, &["0xa", "0xb"]));
        let (accept, missing) = provider_duties(&state, "0xa", 60, |_| false);
        assert_eq!(accept.len(), 1);
        assert!(missing.is_empty());
        let (_, missing) = provider_duties(&state, "0xa", REPAIR_AFTER_SECONDS, |_| false);
        assert_eq!(missing.len(), 1);
        let (accept, _) = provider_duties(&state, "0xa", 10 * 86_400, |_| false);
        assert!(accept.is_empty());
        let (accept, _) = provider_duties(&state, "0xz", 60, |_| false);
        assert!(accept.is_empty());
        let stored = vec![root.clone(), "cd".repeat(32)];
        assert_eq!(
            provider_stale(&state, "0xa", 60, &stored),
            vec!["cd".repeat(32)]
        );
        let late = 10 * 86_400 + crate::storage_market::REFUND_GRACE_SECONDS;
        assert_eq!(provider_stale(&state, "0xa", late, &stored).len(), 2);
        assert!(parse_master_key(&"11".repeat(32)).is_ok());
        assert!(parse_master_key("11").is_err());
    }
}
