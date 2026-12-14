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
    io::Read,
    path::{Path, PathBuf},
};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

/// The image's copy, which a runner that was never switched runs.
const IMAGE_CLIENT: &str = "/usr/local/bin/wrq";

/// A reply whose body may be a file or a short text.
pub(crate) type Reply = Response;

/// The binary the running version is: its `versions/<v>/wrq` in the volume, else `image`.
pub(crate) fn client_binary(root: &Path, image: &Path) -> Option<PathBuf> {
    let volume = crate::switch::binary_of(root, &crate::switch::running_version());
    [volume, image.to_path_buf()]
        .into_iter()
        .find(|path| path.is_file())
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
        serve(root, Path::new(IMAGE_CLIENT), checksum, identity)
            .unwrap_or_else(|| text(StatusCode::NOT_FOUND, "no client binary to serve")),
    )
}

/// The sha256 of the client binary the runner serves, in hex.
pub(crate) fn checksum(root: &Path) -> Option<String> {
    sum_of(&client_binary(root, Path::new(IMAGE_CLIENT))?)
}

pub(crate) fn selected_path(root: &Path) -> Option<String> {
    client_binary(root, Path::new(IMAGE_CLIENT))?
        .to_str()
        .map(str::to_owned)
}

fn sum_of(binary: &Path) -> Option<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut File::open(binary).ok()?, &mut hash).ok()?;
    Some(format!("{:x}", hash.finalize()))
}

fn serve(root: &Path, image: &Path, checksum: bool, identity: Option<&str>) -> Option<Reply> {
    let binary = client_binary(root, image)?;
    let version = crate::switch::running_version();
    let mut file = File::open(binary).ok()?;
    let mut reply = if checksum {
        let mut hash = Sha256::new();
        std::io::copy(&mut file, &mut hash).ok()?;
        let sum = format!("{:x}", hash.finalize());
        let mut response = text(StatusCode::OK, &format!("{sum}  wrq\n"));
        if let Ok(value) = HeaderValue::from_str(&sum) {
            response
                .headers_mut()
                .insert(HeaderName::from_static("x-wrq-client-identity"), value);
        }
        response
    } else if let Some(expected) = identity {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        if format!("{:x}", Sha256::digest(&bytes)) != expected {
            return Some(text(
                StatusCode::PRECONDITION_FAILED,
                "client binary changed",
            ));
        }
        let length = bytes.len();
        binary_response(Body::from(bytes), length)
    } else {
        let length = usize::try_from(file.metadata().ok()?.len()).ok()?;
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
    if let Ok(value) = HeaderValue::from_str(&version) {
        reply
            .headers_mut()
            .insert(HeaderName::from_static("x-wrq-version"), value);
    }
    Some(reply)
}

fn binary_response(body: Body, length: usize) -> Reply {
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
