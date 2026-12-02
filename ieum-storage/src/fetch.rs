//! 여러 제공자에게서 조각을 동시에 나눠 받고, 끊기면 받은 데까지 이어받는다(S1c).
//! 조각마다 root로 검증하고, 다 받은 뒤 파일 전체의 root를 다시 계산해 한 번 더 확인한다.

use std::collections::{HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::Serialize;

use crate::CHUNK_SIZE;
use crate::challenge::{parse_hash, verify_response};
use crate::merkle::{self, Hash};
use crate::net::Client;
use crate::store::Manifest;

pub const MAX_PER_PEER: usize = 8;
/// 연결·응답 오류가 이만큼 쌓인 제공자는 이번 내려받기에서 뺀다.
const MAX_PEER_ERRORS: usize = 3;
const HEADER_LEN: u64 = 40;

#[derive(Debug, Serialize)]
pub struct PeerStat {
    pub peer: String,
    pub chunks: u64,
    pub dropped: bool,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub manifest: Manifest,
    pub resumed_chunks: u64,
    pub peers: Vec<PeerStat>,
}

struct Job {
    root: Hash,
    root_hex: String,
    size_bytes: u64,
    queue: Mutex<VecDeque<u64>>,
    in_flight: AtomicUsize,
    data: Mutex<File>,
    progress: Mutex<File>,
}

/// `<대상>.part`(데이터)와 `<대상>.part.progress`(머리글 + 조각별 완료 표시)를 쓴다.
pub fn download(
    peers: &[String],
    root_hex: &str,
    target: &Path,
    per_peer: usize,
) -> Result<Report, String> {
    if peers.is_empty() {
        return Err("제공자 주소가 하나 이상 필요합니다.".into());
    }
    let per_peer = per_peer.clamp(1, MAX_PER_PEER);
    let root = parse_hash(root_hex)?;
    let manifest = first_manifest(peers, root_hex)?;
    let (part, progress_path) = (sidecar(target, ".part"), sidecar(target, ".part.progress"));
    let (data, mut progress, done) = open_partial(&part, &progress_path, &root, &manifest)?;
    let resumed_chunks = done.len() as u64;
    let pending: VecDeque<u64> = (0..manifest.chunk_count)
        .filter(|i| !done.contains(i))
        .collect();
    progress.flush().map_err(|e| e.to_string())?;

    let job = Arc::new(Job {
        root,
        root_hex: manifest.root_hex.clone(),
        size_bytes: manifest.size_bytes,
        queue: Mutex::new(pending),
        in_flight: AtomicUsize::new(0),
        data: Mutex::new(data),
        progress: Mutex::new(progress),
    });
    let handles: Vec<_> = peers
        .iter()
        .flat_map(|peer| (0..per_peer).map(move |_| peer.clone()))
        .map(|peer| {
            let job = Arc::clone(&job);
            thread::spawn(move || worker(&job, &peer).map(|chunks| (peer, chunks)))
        })
        .collect();

    let mut stats: Vec<PeerStat> = peers
        .iter()
        .map(|peer| PeerStat {
            peer: peer.clone(),
            chunks: 0,
            dropped: false,
        })
        .collect();
    let mut errors = Vec::new();
    for handle in handles {
        let (peer, result) = match handle.join() {
            Ok(Ok((peer, chunks))) => (peer, Ok(chunks)),
            Ok(Err((peer, chunks, error))) => (peer, Err((chunks, error))),
            Err(_) => return Err("내려받기 작업이 비정상 종료했습니다.".into()),
        };
        let stat = stats.iter_mut().find(|s| s.peer == peer).expect("peer");
        match result {
            Ok(chunks) => stat.chunks += chunks,
            Err((chunks, error)) => {
                stat.chunks += chunks;
                stat.dropped = true;
                errors.push(format!("{peer}: {error}"));
            }
        }
    }

    let remaining = job.queue.lock().map_err(|_| "잠금 오류")?.len();
    if remaining > 0 {
        return Err(format!(
            "조각 {remaining}개를 받지 못했습니다(다시 실행하면 이어받습니다). {}",
            errors.join(" / ")
        ));
    }
    job.data
        .lock()
        .map_err(|_| "잠금 오류")?
        .sync_all()
        .map_err(|e| e.to_string())?;
    if let Err(error) = check_whole_file(&part, &root, manifest.chunk_count) {
        let _ = fs::remove_file(&part);
        let _ = fs::remove_file(&progress_path);
        return Err(error);
    }
    fs::rename(&part, target).map_err(|e| format!("파일 이동 실패: {e}"))?;
    let _ = fs::remove_file(&progress_path);
    Ok(Report {
        manifest,
        resumed_chunks,
        peers: stats,
    })
}

fn first_manifest(peers: &[String], root_hex: &str) -> Result<Manifest, String> {
    let mut errors = Vec::new();
    for peer in peers {
        match Client::connect(peer).and_then(|mut client| client.manifest(root_hex)) {
            Ok(manifest) => return Ok(manifest),
            Err(error) => errors.push(format!("{peer}: {error}")),
        }
    }
    Err(format!(
        "목록 정보를 받지 못했습니다. {}",
        errors.join(" / ")
    ))
}

type WorkerError = (String, u64, String);

/// 큐에서 조각 번호를 꺼내 받는다. 실패한 조각은 큐에 되돌려 다른 제공자가 받게 한다.
fn worker(job: &Job, peer: &str) -> Result<u64, WorkerError> {
    let fail = |chunks, error: String| Err((peer.to_string(), chunks, error));
    let mut client = None;
    let (mut chunks, mut errors) = (0u64, 0usize);
    loop {
        let next = job.queue.lock().ok().and_then(|mut q| {
            let index = q.pop_front();
            if index.is_some() {
                job.in_flight.fetch_add(1, Ordering::SeqCst);
            }
            index
        });
        let Some(index) = next else {
            // 다른 작업이 실패해 되돌릴 조각이 남았을 수 있으니 진행 중인 것이 끝날 때까지 기다린다.
            if job.in_flight.load(Ordering::SeqCst) == 0 {
                return Ok(chunks);
            }
            thread::sleep(Duration::from_millis(20));
            continue;
        };
        let result = fetch_one(job, peer, &mut client, index);
        let requeue = |job: &Job| {
            if let Ok(mut q) = job.queue.lock() {
                q.push_back(index);
            }
            job.in_flight.fetch_sub(1, Ordering::SeqCst);
        };
        match result {
            Ok(()) => {
                job.in_flight.fetch_sub(1, Ordering::SeqCst);
                chunks += 1;
            }
            // 검증 실패는 잘못된 데이터를 준 것이므로 바로 뺀다.
            Err(Failure::Bad(error)) => {
                requeue(job);
                return fail(chunks, error);
            }
            Err(Failure::Io(error)) => {
                requeue(job);
                client = None;
                errors += 1;
                if errors >= MAX_PEER_ERRORS {
                    return fail(chunks, error);
                }
            }
            Err(Failure::Local(error)) => {
                requeue(job);
                return fail(chunks, error);
            }
        }
    }
}

enum Failure {
    Io(String),
    Bad(String),
    Local(String),
}

fn fetch_one(
    job: &Job,
    peer: &str,
    client: &mut Option<Client>,
    index: u64,
) -> Result<(), Failure> {
    let peer_client = match client {
        Some(c) => c,
        None => client.insert(Client::connect(peer).map_err(Failure::Io)?),
    };
    let response = peer_client
        .chunk(&job.root_hex, index)
        .map_err(Failure::Io)?;
    verify_response(&job.root, job.size_bytes, index, &response)
        .map_err(|e| Failure::Bad(format!("조각 {index} 검증 실패: {e}")))?;
    let chunk = hex::decode(&response.chunk_hex).map_err(|e| Failure::Bad(e.to_string()))?;
    let local = |e: std::io::Error| Failure::Local(format!("쓰기 실패: {e}"));
    {
        let mut data = job
            .data
            .lock()
            .map_err(|_| Failure::Local("잠금 오류".into()))?;
        data.seek(SeekFrom::Start(index * CHUNK_SIZE as u64))
            .map_err(local)?;
        data.write_all(&chunk).map_err(local)?;
        data.sync_data().map_err(local)?;
    }
    // 데이터가 디스크에 쓰인 뒤에만 완료 표시를 남긴다.
    let mut progress = job
        .progress
        .lock()
        .map_err(|_| Failure::Local("잠금 오류".into()))?;
    progress
        .seek(SeekFrom::Start(HEADER_LEN + index))
        .map_err(local)?;
    progress.write_all(&[1]).map_err(local)
}

fn open_partial(
    part: &Path,
    progress_path: &Path,
    root: &Hash,
    manifest: &Manifest,
) -> Result<(File, File, HashSet<u64>), String> {
    let mut header = root.to_vec();
    header.extend_from_slice(&manifest.size_bytes.to_be_bytes());
    let expected_len = HEADER_LEN + manifest.chunk_count;
    let mut done = HashSet::new();
    if let (Ok(bytes), Ok(meta)) = (fs::read(progress_path), fs::metadata(part)) {
        // 같은 파일을 받던 기록일 때만 이어받는다.
        if bytes.len() as u64 == expected_len
            && bytes[..HEADER_LEN as usize] == header[..]
            && meta.len() == manifest.size_bytes
        {
            done = (0..manifest.chunk_count)
                .filter(|i| bytes[(HEADER_LEN + i) as usize] == 1)
                .collect();
        }
    }
    let io = |e: std::io::Error| format!("임시 파일 실패: {e}");
    let data = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(part)
        .map_err(io)?;
    if done.is_empty() {
        data.set_len(0).map_err(io)?;
        data.set_len(manifest.size_bytes).map_err(io)?;
        let mut fresh = header;
        fresh.resize(expected_len as usize, 0);
        fs::write(progress_path, fresh).map_err(io)?;
    }
    let progress = OpenOptions::new()
        .write(true)
        .open(progress_path)
        .map_err(io)?;
    Ok((data, progress, done))
}

/// 이어받은 조각도 포함해 파일 전체로 root를 다시 계산한다.
fn check_whole_file(part: &Path, root: &Hash, chunk_count: u64) -> Result<(), String> {
    let mut file = File::open(part).map_err(|e| e.to_string())?;
    let mut leaves = Vec::with_capacity(chunk_count as usize);
    let mut buffer = vec![0u8; CHUNK_SIZE];
    loop {
        let mut filled = 0;
        while filled < CHUNK_SIZE {
            match file
                .read(&mut buffer[filled..])
                .map_err(|e| e.to_string())?
            {
                0 => break,
                n => filled += n,
            }
        }
        if filled == 0 {
            break;
        }
        leaves.push(merkle::leaf_hash(&buffer[..filled]));
    }
    if leaves.len() as u64 != chunk_count || merkle::root(&leaves)? != *root {
        return Err("완성 파일의 root가 맞지 않아 지웠습니다. 다시 받아 주세요.".into());
    }
    Ok(())
}

fn sidecar(target: &Path, suffix: &str) -> PathBuf {
    let mut name = target.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::serve;
    use crate::store::ChunkStore;
    use std::net::TcpListener;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ieum-fetch-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn source(dir: &Path, size: usize) -> PathBuf {
        let path = dir.join("source.bin");
        let data: Vec<u8> = (0..size).map(|i| (i * 7 % 253) as u8).collect();
        fs::write(&path, data).unwrap();
        path
    }

    fn provider(dir: &Path, name: &str, source: &Path) -> (String, Manifest) {
        let store = ChunkStore::open(dir.join(name), 1 << 30).unwrap();
        let manifest = store.import(source).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        thread::spawn(move || serve(Arc::new(store), listener));
        (addr, manifest)
    }

    #[test]
    fn splits_chunks_across_peers_and_skips_dead_peer() {
        let dir = temp_dir("multi");
        let src = source(&dir, CHUNK_SIZE * 6 + 123);
        let (a, manifest) = provider(&dir, "a", &src);
        let (b, _) = provider(&dir, "b", &src);
        // 아무도 듣지 않는 주소: 연결 실패로 빠져야 한다.
        let dead = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_addr = dead.local_addr().unwrap().to_string();
        drop(dead);
        let out = dir.join("out.bin");
        let report = download(&[dead_addr, a, b], &manifest.root_hex, &out, 2).unwrap();
        assert_eq!(fs::read(&out).unwrap(), fs::read(&src).unwrap());
        assert_eq!(report.peers.iter().map(|p| p.chunks).sum::<u64>(), 7);
        assert!(report.peers[0].dropped);
        assert!(!sidecar(&out, ".part.progress").exists());
    }

    #[test]
    fn resumes_from_progress_and_rejects_corrupt_resume() {
        let dir = temp_dir("resume");
        let src = source(&dir, CHUNK_SIZE * 3 + 10);
        let (a, manifest) = provider(&dir, "a", &src);
        let out = dir.join("out.bin");
        let root = parse_hash(&manifest.root_hex).unwrap();

        // 조각 0, 2를 이미 받은 상태를 만든다.
        let original = fs::read(&src).unwrap();
        let (_, _, _) = open_partial(
            &sidecar(&out, ".part"),
            &sidecar(&out, ".part.progress"),
            &root,
            &manifest,
        )
        .unwrap();
        let mut part = fs::read(sidecar(&out, ".part")).unwrap();
        part[..CHUNK_SIZE].copy_from_slice(&original[..CHUNK_SIZE]);
        part[2 * CHUNK_SIZE..3 * CHUNK_SIZE]
            .copy_from_slice(&original[2 * CHUNK_SIZE..3 * CHUNK_SIZE]);
        fs::write(sidecar(&out, ".part"), &part).unwrap();
        let mut progress = fs::read(sidecar(&out, ".part.progress")).unwrap();
        progress[HEADER_LEN as usize] = 1;
        progress[HEADER_LEN as usize + 2] = 1;
        fs::write(sidecar(&out, ".part.progress"), &progress).unwrap();

        let report = download(std::slice::from_ref(&a), &manifest.root_hex, &out, 1).unwrap();
        assert_eq!(report.resumed_chunks, 2);
        assert_eq!(report.peers[0].chunks, 2);
        assert_eq!(fs::read(&out).unwrap(), original);

        // 이어받을 데이터가 손상됐으면 마지막 확인에서 지운다.
        fs::remove_file(&out).unwrap();
        part[5] ^= 0xff;
        fs::write(sidecar(&out, ".part"), &part).unwrap();
        fs::write(sidecar(&out, ".part.progress"), &progress).unwrap();
        assert!(download(&[a], &manifest.root_hex, &out, 1).is_err());
        assert!(!sidecar(&out, ".part").exists());
    }
}
