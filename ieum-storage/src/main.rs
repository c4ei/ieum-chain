use std::net::TcpListener;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use ieum_storage::challenge::{ChallengeResponse, challenge_index, parse_hash, verify_response};
use ieum_storage::store::ChunkStore;
use ieum_storage::{fetch, net};

const USAGE: &str = "\
ieum-storage (S1 시제품) — 메인 노드 서버에는 설치하지 마세요.

사용법:
  ieum-storage import    --store DIR --capacity-gib N --file FILE
  ieum-storage list      --store DIR
  ieum-storage challenge --root ROOT --chunks N --block-hash H --deal ID --peer PEER
  ieum-storage respond   --store DIR --root ROOT --index I
  ieum-storage verify    --root ROOT --size BYTES --index I --response FILE
  ieum-storage check     --store DIR --root ROOT
  ieum-storage export    --store DIR --root ROOT --out FILE
  ieum-storage serve     --store DIR --listen ADDR:PORT
  ieum-storage download  --peer ADDR:PORT [--peer ADDR:PORT ...] --root ROOT --out FILE [--per-peer N]
                         (여러 제공자에게서 나눠 받고, 끊기면 다시 실행해 이어받기)
  ieum-storage remote-verify --peer ADDR:PORT --root ROOT --size BYTES --index I";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("오류: {error}\n\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<String, String> {
    let command = args.first().ok_or("명령이 없습니다.")?;
    let options = Options(&args[1..]);
    match command.as_str() {
        "import" => {
            let capacity: u64 = options.number("--capacity-gib")?;
            let store = ChunkStore::open(options.get("--store")?, capacity << 30)?;
            let manifest = store.import(Path::new(options.get("--file")?))?;
            to_json(&manifest)
        }
        "list" => to_json(&open_existing(&options)?.list()?),
        "challenge" => {
            let index = challenge_index(
                options.get("--block-hash")?,
                options.get("--deal")?,
                options.get("--peer")?,
                options.number("--chunks")?,
            )?;
            parse_hash(options.get("--root")?)?;
            Ok(index.to_string())
        }
        "respond" => {
            let store = open_existing(&options)?;
            to_json(&store.respond(options.get("--root")?, options.number("--index")?)?)
        }
        "verify" => {
            let bytes = std::fs::read(options.get("--response")?)
                .map_err(|e| format!("응답 파일 읽기 실패: {e}"))?;
            let response: ChallengeResponse =
                serde_json::from_slice(&bytes).map_err(|e| format!("응답 형식 오류: {e}"))?;
            verify_response(
                &parse_hash(options.get("--root")?)?,
                options.number("--size")?,
                options.number("--index")?,
                &response,
            )?;
            Ok("통과".into())
        }
        "check" => {
            open_existing(&options)?.self_check(options.get("--root")?)?;
            Ok("정상".into())
        }
        "export" => {
            let store = open_existing(&options)?;
            store.export(options.get("--root")?, Path::new(options.get("--out")?))?;
            Ok("복원 완료".into())
        }
        "serve" => {
            let store = Arc::new(open_existing(&options)?);
            let listen = options.get("--listen")?;
            let listener =
                TcpListener::bind(listen).map_err(|e| format!("{listen} 열기 실패: {e}"))?;
            eprintln!("조각 제공 시작: {listen}");
            net::serve(store, listener)?;
            Ok("종료".into())
        }
        "download" => {
            let per_peer = match options.get("--per-peer") {
                Ok(_) => options.number("--per-peer")?,
                Err(_) => 2,
            };
            let report = fetch::download(
                &options.peers()?,
                options.get("--root")?,
                Path::new(options.get("--out")?),
                per_peer,
            )?;
            to_json(&report)
        }
        "remote-verify" => {
            net::remote_verify(
                options.get("--peer")?,
                options.get("--root")?,
                options.number("--size")?,
                options.number("--index")?,
            )?;
            Ok("통과".into())
        }
        "help" | "--help" | "-h" => Ok(USAGE.into()),
        other => Err(format!("알 수 없는 명령: {other}")),
    }
}

// 조회 명령은 용량 제한을 쓰지 않으므로 최대값으로 연다.
fn open_existing(options: &Options) -> Result<ChunkStore, String> {
    ChunkStore::open(options.get("--store")?, u64::MAX)
}

fn to_json<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string_pretty(value).map_err(|e| e.to_string())
}

struct Options<'a>(&'a [String]);

impl Options<'_> {
    fn get(&self, name: &str) -> Result<&str, String> {
        self.0
            .iter()
            .position(|arg| arg == name)
            .and_then(|i| self.0.get(i + 1))
            .map(String::as_str)
            .ok_or_else(|| format!("{name} 값이 필요합니다."))
    }

    /// `--peer`를 여러 번 쓰거나 쉼표로 이어 쓸 수 있다.
    fn peers(&self) -> Result<Vec<String>, String> {
        let peers: Vec<String> = self
            .0
            .windows(2)
            .filter(|pair| pair[0] == "--peer")
            .flat_map(|pair| pair[1].split(','))
            .map(str::trim)
            .filter(|peer| !peer.is_empty())
            .map(String::from)
            .collect();
        if peers.is_empty() {
            return Err("--peer 값이 필요합니다.".into());
        }
        Ok(peers)
    }

    fn number<T: std::str::FromStr>(&self, name: &str) -> Result<T, String> {
        self.get(name)?
            .parse()
            .map_err(|_| format!("{name}는 숫자여야 합니다."))
    }
}
