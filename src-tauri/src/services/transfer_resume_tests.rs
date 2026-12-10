use super::*;
use russh_sftp::protocol::{Attrs, Data, File, Handle, Name, Status, StatusCode};
use std::sync::atomic::{AtomicU64, Ordering};

struct SourceServer {
    bytes: Arc<Mutex<Vec<u8>>>,
    mtime: Arc<Mutex<u32>>,
    bytes_read: Arc<AtomicU64>,
}
impl russh_sftp::server::Handler for SourceServer {
    type Error = StatusCode;
    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }
    async fn open(
        &mut self,
        id: u32,
        _: String,
        _: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        Ok(Handle {
            id,
            handle: "source".into(),
        })
    }
    async fn fstat(&mut self, id: u32, _: String) -> Result<Attrs, Self::Error> {
        Ok(Attrs {
            id,
            attrs: FileAttributes {
                size: Some(self.bytes.lock().unwrap().len() as u64),
                mtime: Some(*self.mtime.lock().unwrap()),
                permissions: Some(0o100644),
                ..Default::default()
            },
        })
    }
    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.fstat(id, path).await
    }
    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.fstat(id, path).await
    }
    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        Ok(Name {
            id,
            files: vec![File::dummy(path)],
        })
    }
    async fn read(
        &mut self,
        id: u32,
        _: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let bytes = self.bytes.lock().unwrap();
        if offset >= bytes.len() as u64 {
            return Err(StatusCode::Eof);
        }
        let end = bytes.len().min(offset as usize + len as usize);
        let chunk = bytes[offset as usize..end].to_vec();
        self.bytes_read
            .fetch_add(chunk.len() as u64, Ordering::SeqCst);
        Ok(Data { id, data: chunk })
    }
    async fn close(&mut self, id: u32, _: String) -> Result<Status, Self::Error> {
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        })
    }
}

async fn source_session(
    bytes: Arc<Mutex<Vec<u8>>>,
    mtime: Arc<Mutex<u32>>,
    bytes_read: Arc<AtomicU64>,
) -> RusshSftpSession {
    let (client, server) = tokio::io::duplex(262144);
    russh_sftp::server::run(
        server,
        SourceServer {
            bytes,
            mtime,
            bytes_read,
        },
    )
    .await;
    RusshSftpSession::new(client).await.unwrap()
}

fn digest(bytes: &[u8]) -> String {
    let mut hash = Context::new(&SHA256);
    hash.update(bytes);
    digest_hex(hash)
}

#[tokio::test]
async fn trusted_download_resumes_only_matching_prefix_and_truncates_unconfirmed_tail() {
    for scenario in [
        "valid",
        "missing",
        "corrupt",
        "route-changed",
        "same-size-source-changed",
        "out-of-bounds",
    ] {
        let (_store, context) = crate::storage::transfer_resume::test_context();
        let dir = std::env::temp_dir().join(format!("zterm-resume-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).await.unwrap();
        let dir = fs::canonicalize(&dir).await.unwrap();
        let target = dir.join("target.txt");
        fs::write(&target, b"original").await.unwrap();
        let partial = dir.join(format!(".zterm-{}.partial", uuid::Uuid::new_v4()));
        let bytes = Arc::new(Mutex::new(b"trusted file payload".to_vec()));
        let mtime = Arc::new(Mutex::new(1u32));
        let bytes_read = Arc::new(AtomicU64::new(0));
        let source = bytes.lock().unwrap().clone();
        let mut manifest = new_manifest(
            binding(&[
                "download",
                "route",
                "/source",
                &target.to_string_lossy(),
                "overwrite",
            ]),
            partial.to_string_lossy().into_owned(),
            source.len() as u64,
            remote_source_fingerprint(source.len() as u64, Some(1)),
        );
        manifest.confirmed_offset = 7;
        manifest.prefix_sha256 = digest(&source[..7]);
        fs::write(&partial, b"trustedUNCONFIRMED TAIL")
            .await
            .unwrap();
        match scenario {
            "missing" => {
                fs::remove_file(&partial).await.unwrap();
            }
            "corrupt" => {
                fs::write(&partial, b"WRONG!!").await.unwrap();
            }
            "route-changed" => {
                manifest.binding = "different route".into();
            }
            "same-size-source-changed" => {
                bytes.lock().unwrap()[0] = b'X';
                *mtime.lock().unwrap() = 2;
            }
            "out-of-bounds" => {
                manifest.confirmed_offset = 9999;
            }
            _ => {}
        }
        context.save(&manifest).unwrap();
        let sftp = source_session(
            Arc::clone(&bytes),
            Arc::clone(&mtime),
            Arc::clone(&bytes_read),
        )
        .await;
        let mut progress = Vec::new();
        download(
            &sftp,
            &context,
            "route",
            "/source",
            &target,
            TransferConflictPolicy::Overwrite,
            None,
            &mut |update| {
                progress.push(update.transferred_bytes);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(
            progress[0],
            if scenario == "valid" { 7 } else { 0 },
            "{scenario}"
        );
        let expected_wire_bytes = if scenario == "valid" {
            source.len() as u64 - 7
        } else {
            source.len() as u64
        };
        assert_eq!(
            bytes_read.load(Ordering::SeqCst),
            expected_wire_bytes,
            "download must transfer exactly 1.00x remaining bytes in scenario {scenario}"
        );
        assert_eq!(
            fs::read(&target).await.unwrap(),
            *bytes.lock().unwrap(),
            "{scenario}"
        );
        assert!(context.load().unwrap().is_none());
        if matches!(
            scenario,
            "valid" | "corrupt" | "route-changed" | "same-size-source-changed" | "out-of-bounds"
        ) {
            assert!(
                !partial.exists(),
                "owned partial file should be cleaned up in scenario {scenario}"
            );
        }
        sftp.close().await.unwrap();
        fs::remove_dir_all(dir).await.unwrap();
    }
}

#[tokio::test]
async fn download_rejects_source_metadata_drift_during_transfer_and_downloads_once() {
    let (_store, context) = crate::storage::transfer_resume::test_context();
    let dir = std::env::temp_dir().join(format!("zterm-resume-mutate-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir).await.unwrap();
    let target = dir.join("target.txt");
    fs::write(&target, b"original").await.unwrap();
    let bytes = Arc::new(Mutex::new(b"trusted file payload".to_vec()));
    let mtime = Arc::new(Mutex::new(1u32));
    let bytes_read = Arc::new(AtomicU64::new(0));
    let sftp = source_session(
        Arc::clone(&bytes),
        Arc::clone(&mtime),
        Arc::clone(&bytes_read),
    )
    .await;
    let mtime_for_cb = Arc::clone(&mtime);
    let error = download(
        &sftp,
        &context,
        "route",
        "/source",
        &target,
        TransferConflictPolicy::Overwrite,
        None,
        &mut |update| {
            if update.transferred_bytes > 0 {
                bytes.lock().unwrap()[0] = b'X';
                *mtime_for_cb.lock().unwrap() = 2;
            }
            Ok(())
        },
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("源文件发生变化"));
    assert_eq!(bytes_read.load(Ordering::SeqCst), 20);
    assert_eq!(fs::read(&target).await.unwrap(), b"original");
    assert!(context.load().unwrap().is_none());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    sftp.close().await.unwrap();
    fs::remove_dir_all(dir).await.unwrap();
}

#[tokio::test]
async fn hash_remote_reads_at_most_requested_prefix_bytes() {
    let payload = vec![0x5Au8; 256 * 1024];
    let bytes = Arc::new(Mutex::new(payload.clone()));
    let mtime = Arc::new(Mutex::new(1u32));
    let bytes_read = Arc::new(AtomicU64::new(0));
    let sftp = source_session(bytes, mtime, Arc::clone(&bytes_read)).await;
    let mut file = sftp.open("/source").await.unwrap();
    let prefix_len = 1024u64;
    let hash = digest_hex(hash_remote(&mut file, prefix_len, None).await.unwrap());
    assert_eq!(hash, digest(&payload[..prefix_len as usize]));
    assert!(
        bytes_read.load(Ordering::SeqCst) <= prefix_len,
        "hash_remote read {} bytes for prefix_len={prefix_len}",
        bytes_read.load(Ordering::SeqCst)
    );
    sftp.close().await.unwrap();
}

#[test]
fn partial_ownership_rejects_external_paths_and_invalid_names() {
    assert!(!owned_remote_partial(
        "/elsewhere/.zterm-00000000-0000-0000-0000-000000000000.partial",
        "/target/file"
    ));
    assert!(!owned_remote_partial(
        "/target/user.partial",
        "/target/file"
    ));
    assert!(owned_remote_partial(
        "/target/.zterm-00000000-0000-0000-0000-000000000000.partial",
        "/target/file"
    ));
    assert!(!valid_partial_name(".zterm-../../other.partial"));
}
