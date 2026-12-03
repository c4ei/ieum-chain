//! IEUM 파일 저장 제공자 시제품(S1).
//! 설계: `docs/STORAGE_SERVICE_DESIGN.md`. 메인 노드(검증자) 서버에는 설치하지 않는다.

pub mod challenge;
pub mod crypt;
pub mod fetch;
pub mod merkle;
pub mod net;
pub mod store;

pub const CHUNK_SIZE: usize = 1024 * 1024;
/// 확인용 블록 크기. 조각 하나에 256개.
pub const BLOCK_SIZE: usize = 4 * 1024;
