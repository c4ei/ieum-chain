//! 제공자 간·검증자↔제공자 조각 전송(S1b). 표준 TCP + 길이 접두 JSON 프레임.
//! 목록 조회는 없다: root를 아는 사람만 해당 파일 조각을 요청할 수 있다.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::challenge::{ChallengeResponse, chunk_count_for, parse_hash, verify_response};
use crate::store::{ChunkStore, Manifest};

/// 1 MiB 조각의 hex(2 MiB)와 형제 해시를 담고도 남는 크기.
pub const MAX_FRAME: usize = 4 * 1024 * 1024;
/// 설계의 확인 질문 제한 시간(30초)과 같다.
pub const IO_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_CONNECTIONS: usize = 32;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Manifest { root_hex: String },
    Chunk { root_hex: String, index: u64 },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Manifest(Manifest),
    Chunk(ChallengeResponse),
    Error { message: String },
}

pub fn write_frame<T: Serialize>(stream: &mut impl Write, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_FRAME {
        return Err("프레임이 너무 큽니다.".into());
    }
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .and_then(|_| stream.write_all(&bytes))
        .and_then(|_| stream.flush())
        .map_err(|e| format!("전송 실패: {e}"))
}

/// 연결이 정상 종료되면 `Ok(None)`.
pub fn read_frame<T: for<'de> Deserialize<'de>>(
    stream: &mut impl Read,
) -> Result<Option<T>, String> {
    let mut header = [0u8; 4];
    match stream.read_exact(&mut header) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(format!("수신 실패: {e}")),
    }
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_FRAME {
        return Err("프레임이 너무 큽니다.".into());
    }
    let mut body = vec![0u8; len];
    stream
        .read_exact(&mut body)
        .map_err(|e| format!("수신 실패: {e}"))?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|e| format!("형식 오류: {e}"))
}

/// 연결마다 스레드 하나, 동시 연결은 `MAX_CONNECTIONS`까지만 받는다.
pub fn serve(store: Arc<ChunkStore>, listener: TcpListener) -> Result<(), String> {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::SeqCst);
            let _ = write_frame(&mut stream, &error("연결이 너무 많습니다."));
            continue;
        }
        let store = Arc::clone(&store);
        let active = Arc::clone(&active);
        thread::spawn(move || {
            let _ = handle(&store, &mut stream);
            active.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(())
}

fn handle(store: &ChunkStore, stream: &mut TcpStream) -> Result<(), String> {
    set_timeouts(stream)?;
    while let Some(request) = read_frame::<Request>(stream)? {
        let response = match request {
            Request::Manifest { root_hex } => store.manifest(&root_hex).map(Response::Manifest),
            Request::Chunk { root_hex, index } => {
                store.respond(&root_hex, index).map(Response::Chunk)
            }
        }
        .unwrap_or_else(|message| error(&message));
        write_frame(stream, &response)?;
    }
    Ok(())
}

fn error(message: &str) -> Response {
    Response::Error {
        message: message.into(),
    }
}

fn set_timeouts(stream: &TcpStream) -> Result<(), String> {
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .and_then(|_| stream.set_write_timeout(Some(IO_TIMEOUT)))
        .map_err(|e| e.to_string())
}

pub struct Client {
    stream: TcpStream,
}

impl Client {
    pub fn connect(addr: &str) -> Result<Self, String> {
        let target = addr
            .to_socket_addrs()
            .map_err(|e| format!("주소 오류: {e}"))?
            .next()
            .ok_or("주소를 찾지 못했습니다.")?;
        let stream = TcpStream::connect_timeout(&target, IO_TIMEOUT)
            .map_err(|e| format!("연결 실패: {e}"))?;
        set_timeouts(&stream)?;
        Ok(Self { stream })
    }

    pub fn request(&mut self, request: &Request) -> Result<Response, String> {
        write_frame(&mut self.stream, request)?;
        match read_frame(&mut self.stream)? {
            Some(Response::Error { message }) => Err(format!("상대 오류: {message}")),
            Some(response) => Ok(response),
            None => Err("상대가 연결을 끊었습니다.".into()),
        }
    }

    pub fn manifest(&mut self, root_hex: &str) -> Result<Manifest, String> {
        match self.request(&Request::Manifest {
            root_hex: root_hex.into(),
        })? {
            Response::Manifest(manifest) if manifest.root_hex.eq_ignore_ascii_case(root_hex) => {
                chunk_count_for(manifest.size_bytes)
                    .ok()
                    .filter(|count| *count == manifest.chunk_count)
                    .ok_or("상대 목록 정보가 맞지 않습니다.")?;
                Ok(manifest)
            }
            _ => Err("예상하지 못한 응답입니다.".into()),
        }
    }

    pub fn chunk(&mut self, root_hex: &str, index: u64) -> Result<ChallengeResponse, String> {
        match self.request(&Request::Chunk {
            root_hex: root_hex.into(),
            index,
        })? {
            Response::Chunk(response) => Ok(response),
            _ => Err("예상하지 못한 응답입니다.".into()),
        }
    }
}

/// 검증자용: 원격 제공자에게 조각 하나를 받아 메모리에서만 확인한다.
pub fn remote_verify(
    addr: &str,
    root_hex: &str,
    size_bytes: u64,
    index: u64,
) -> Result<(), String> {
    let root = parse_hash(root_hex)?;
    let response = Client::connect(addr)?.chunk(root_hex, index)?;
    verify_response(&root, size_bytes, index, &response)
}

/// 조각마다 root에 대해 검증하며 받는다. 하나라도 틀리면 임시 파일을 지우고 실패한다.
pub fn download(addr: &str, root_hex: &str, target: &Path) -> Result<Manifest, String> {
    let root = parse_hash(root_hex)?;
    let mut client = Client::connect(addr)?;
    let manifest = client.manifest(root_hex)?;
    let partial = target.with_extension("part");
    let result = (|| {
        let mut output = File::create(&partial).map_err(|e| format!("출력 파일 실패: {e}"))?;
        for index in 0..manifest.chunk_count {
            let response = client.chunk(root_hex, index)?;
            verify_response(&root, manifest.size_bytes, index, &response)
                .map_err(|e| format!("조각 {index} 검증 실패: {e}"))?;
            let chunk = hex::decode(&response.chunk_hex).map_err(|e| e.to_string())?;
            output
                .write_all(&chunk)
                .map_err(|e| format!("쓰기 실패: {e}"))?;
        }
        output.sync_all().map_err(|e| e.to_string())?;
        fs::rename(&partial, target).map_err(|e| format!("파일 이동 실패: {e}"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result.map(|_| manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ieum-net-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn start(dir: &Path, size: usize) -> (String, Manifest) {
        let source = dir.join("source.bin");
        let data: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
        fs::write(&source, data).unwrap();
        let store = ChunkStore::open(dir.join("store"), 1 << 30).unwrap();
        let manifest = store.import(&source).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let store = Arc::new(store);
        thread::spawn(move || serve(store, listener));
        (addr, manifest)
    }

    #[test]
    fn download_and_remote_verify_roundtrip() {
        let dir = temp_dir("roundtrip");
        let (addr, manifest) = start(&dir, crate::CHUNK_SIZE * 2 + 777);
        let out = dir.join("out.bin");
        download(&addr, &manifest.root_hex, &out).unwrap();
        assert_eq!(
            fs::read(&out).unwrap(),
            fs::read(dir.join("source.bin")).unwrap()
        );
        remote_verify(&addr, &manifest.root_hex, manifest.size_bytes, 2).unwrap();
        assert!(remote_verify(&addr, &manifest.root_hex, manifest.size_bytes + 1, 2).is_err());
    }

    #[test]
    fn unknown_root_and_bad_index_are_errors() {
        let dir = temp_dir("errors");
        let (addr, manifest) = start(&dir, 1000);
        let unknown = "ab".repeat(32);
        assert!(download(&addr, &unknown, &dir.join("x.bin")).is_err());
        assert!(!dir.join("x.part").exists());
        assert!(remote_verify(&addr, &manifest.root_hex, manifest.size_bytes, 5).is_err());
        let mut client = Client::connect(&addr).unwrap();
        assert!(client.chunk("../../etc", 0).is_err());
    }

    #[test]
    fn oversized_frame_is_rejected() {
        let mut bytes = ((MAX_FRAME + 1) as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(b"{}");
        assert!(read_frame::<Request>(&mut bytes.as_slice()).is_err());
        assert_eq!(read_frame::<Request>(&mut [].as_slice()).unwrap(), None);
    }
}
