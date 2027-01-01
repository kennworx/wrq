//! The runner's own client: `GET /download/wrq` is the `wrq` binary this runner runs, and
//! `GET /download/wrq.sha256` its checksum, both read-only and open. Protocol and ledger of a client
//! fetched from here always match the runner that served it.
use axum::{
    body::Body,
    http::{header, HeaderName, HeaderValue, StatusCode},
    response::Response,
};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

/// The image's copy, which a runner that was never switched runs.
const IMAGE_CLIENT: &str = "/usr/local/bin/wrq";

/// A reply whose body may be a file or a short text.
pub(crate) type Reply = Response;

/// The binary the running version is: its `versions/<v>/wrq` in the volume, else `image`.
pub(super) fn client_binary(root: &Path, image: &Path) -> io::Result<(PathBuf, File)> {
    let volume = crate::switch::binary_of(root, &crate::switch::running_version());
    for path in [volume, image.to_path_buf()] {
        // Open before inspecting the candidate. A disappearing volume copy falls back
        // to the image; a non-regular file must not block the caller.
        let file = match File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if file.metadata()?.is_file() {
            return Ok((path, file));
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

/// The answer to a `GET` of a download path, or nothing when the path is not one.
pub(crate) fn reply(path: &str, root: &Path) -> Option<Reply> {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let checksum = match path {
        "/download/wrq" => false,
        "/download/wrq.sha256" => true,
        _ => return None,
    };
    let identity = query.strip_prefix("identity=");
    Some(
        serve(root, checksum, identity).unwrap_or_else(|error| match error {
            DownloadError::Missing => text(StatusCode::NOT_FOUND, "no client binary to serve"),
            DownloadError::Changed => {
                text(StatusCode::PRECONDITION_FAILED, "client binary changed")
            }
            DownloadError::Read => text(
                StatusCode::INTERNAL_SERVER_ERROR,
                "cannot read client binary",
            ),
        }),
    )
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl FileStamp {
    fn read(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DownloadError {
    Missing,
    Changed,
    Read,
}

impl From<io::Error> for DownloadError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound => Self::Missing,
            _ => Self::Read,
        }
    }
}

// One running client per process. Serialize misses so concurrent probes hash it only once.
#[derive(Default)]
pub(super) struct ChecksumCache(Mutex<Option<(FileStamp, String)>>);

static CLIENT_CHECKSUM: ChecksumCache = ChecksumCache(Mutex::new(None));

impl ChecksumCache {
    pub(super) fn get(
        &self,
        mut open: impl FnMut() -> io::Result<File>,
    ) -> Result<String, DownloadError> {
        let mut cached = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut file = open()?;
        let mut stamp = FileStamp::read(&file)?;
        for _ in 0..2 {
            if let Some((_, sum)) = cached.as_ref().filter(|(key, _)| *key == stamp) {
                return Ok(sum.clone());
            }

            let mut hash = Sha256::new();
            std::io::copy(&mut file, &mut hash)?;
            // Reopen the selected path: the old descriptor can survive an atomic replacement.
            file = open()?;
            let current = FileStamp::read(&file)?;
            if current == stamp {
                let sum = format!("{:x}", hash.finalize());
                *cached = Some((stamp, sum.clone()));
                return Ok(sum);
            }
            stamp = current;
        }
        Err(DownloadError::Changed)
    }
}

/// Return the path actually hashed, even when the retry switched to the image copy.
pub(crate) fn checksum(root: &Path) -> Result<(PathBuf, String), DownloadError> {
    let mut path = PathBuf::new();
    let sum = CLIENT_CHECKSUM.get(|| {
        let (selected, file) = client_binary(root, Path::new(IMAGE_CLIENT))?;
        path = selected;
        Ok(file)
    })?;
    Ok((path, sum))
}

fn serve(root: &Path, checksum_only: bool, identity: Option<&str>) -> Result<Reply, DownloadError> {
    let version = crate::switch::running_version();
    let mut reply = if checksum_only {
        let (_, sum) = checksum(root)?;
        let mut response = text(StatusCode::OK, &format!("{sum}  wrq\n"));
        if let Ok(value) = HeaderValue::from_str(&sum) {
            response
                .headers_mut()
                .insert(HeaderName::from_static("x-wrq-client-identity"), value);
        }
        response
    } else {
        let (_, file) = client_binary(root, Path::new(IMAGE_CLIENT))?;
        download(file, identity)?
    };
    if let Ok(value) = HeaderValue::from_str(&version) {
        reply
            .headers_mut()
            .insert(HeaderName::from_static("x-wrq-version"), value);
    }
    Ok(reply)
}

fn download(mut file: File, identity: Option<&str>) -> Result<Reply, DownloadError> {
    let reply = if let Some(expected) = identity {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        if format!("{:x}", Sha256::digest(&bytes)) != expected {
            return Err(DownloadError::Changed);
        }
        let length = bytes.len() as u64;
        binary_response(Body::from(bytes), length)
    } else {
        let length = file.metadata()?.len();
        let (send, receive) = mpsc::channel::<std::io::Result<axum::body::Bytes>>(2);
        wrq_runner::io_runtime().spawn_blocking(move || {
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                match file.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        let chunk = axum::body::Bytes::copy_from_slice(
                            buffer.get(..count).unwrap_or_default(),
                        );
                        if send.blocking_send(Ok(chunk)).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _sent = send.blocking_send(Err(error));
                        break;
                    }
                }
            }
        });
        binary_response(Body::from_stream(ReceiverStream::new(receive)), length)
    };
    Ok(reply)
}

fn binary_response(body: Body, length: u64) -> Reply {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, length)
        .body(body)
        .unwrap_or_else(|_| text(StatusCode::INTERNAL_SERVER_ERROR, "download build failed"))
}

fn text(code: StatusCode, body: &str) -> Reply {
    Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, "text/plain")
        .header(header::CONTENT_LENGTH, body.len())
        .body(Body::from(body.to_owned()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}
