use super::*;
use hyper::service::service_fn;
use hyper::Response;
use tokio::net::UnixListener;

async fn spawn_mock_socket(
    handler: impl Fn(Request<hyper::body::Incoming>) -> Response<Full<Bytes>> + Send + Sync + 'static,
) -> (tempfile::TempDir, PathBuf, tokio::task::JoinHandle<()>) {
    let dir = tempfile::Builder::new()
        .prefix("wrq-sock-")
        .tempdir()
        .unwrap();
    let sock_path = dir.path().join("c.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let handler = std::sync::Arc::new(handler);
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let h = std::sync::Arc::clone(&handler);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req| {
                    let h = std::sync::Arc::clone(&h);
                    async move { Ok::<_, std::convert::Infallible>(h(req)) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });
    (dir, sock_path, task)
}

#[test]
fn wait_container_parses_exit_code_and_error() {
    crate::io_runtime().block_on(async {
        let (_dir, sock, task) = spawn_mock_socket(|req| {
            assert_eq!(req.method(), Method::POST);
            match req.uri().path() {
                "/containers/ok-1/wait" => Response::builder()
                    .status(StatusCode::OK)
                    .body(Full::new(Bytes::from_static(br#"{"StatusCode":0}"#)))
                    .unwrap(),
                "/containers/err-1/wait" => Response::builder()
                    .status(StatusCode::OK)
                    .body(Full::new(Bytes::from_static(
                        br#"{"StatusCode":137,"Error":{"Message":"oom killed"}}"#,
                    )))
                    .unwrap(),
                _ => Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(Full::new(Bytes::from_static(b"no such container")))
                    .unwrap(),
            }
        })
        .await;

        assert_eq!(wait_container(&sock, "ok-1").await.unwrap(), 0);
        let err = wait_container(&sock, "err-1").await.unwrap_err();
        assert!(err.to_string().contains("oom killed"));
        let missing = wait_container(&sock, "missing").await.unwrap_err();
        assert!(missing.to_string().contains("404"));
        task.abort();
    });
}

#[test]
fn inspect_and_actions_over_unix_socket() {
    crate::io_runtime().block_on(async {
        let (_dir, sock, task) = spawn_mock_socket(|req| match (req.method(), req.uri().path()) {
            (&Method::GET, "/containers/c1/json") => Response::builder()
                .status(StatusCode::OK)
                .body(Full::new(Bytes::from_static(br#"{"Id":"c1"}"#)))
                .unwrap(),
            (&Method::GET, "/containers/gone/json") => Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Full::new(Bytes::from_static(b"not found")))
                .unwrap(),
            (&Method::POST, "/containers/c1/pause") => Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(Full::new(Bytes::new()))
                .unwrap(),
            (&Method::POST, "/containers/c1/stop") => Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .body(Full::new(Bytes::new()))
                .unwrap(),
            (&Method::GET, "/images/json") => Response::builder()
                .status(StatusCode::OK)
                .body(Full::new(Bytes::from_static(
                    br#"[{"Id":"sha256:aaa"},{"Id":"sha256:bbb"}]"#,
                )))
                .unwrap(),
            (&Method::DELETE, "/images/sha256:aaa") => Response::builder()
                .status(StatusCode::OK)
                .body(Full::new(Bytes::from_static(b"[]")))
                .unwrap(),
            (&Method::DELETE, "/images/sha256:missing") => Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Full::new(Bytes::from_static(b"no such image")))
                .unwrap(),
            _ => Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .body(Full::new(Bytes::from_static(b"boom")))
                .unwrap(),
        })
        .await;

        let body = inspect_container(&sock, "c1", Duration::from_secs(2))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(body, br#"{"Id":"c1"}"#);
        assert!(inspect_container(&sock, "gone", Duration::from_secs(2))
            .await
            .unwrap()
            .is_none());
        container_action(&sock, "c1", "pause", Duration::from_secs(2))
            .await
            .unwrap();
        container_action(&sock, "c1", "stop", Duration::from_secs(2))
            .await
            .unwrap();
        assert!(container_action(&sock, "c1", "bad", Duration::from_secs(2))
            .await
            .is_err());
        let dangling = dangling_image_ids(&sock, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(dangling, vec!["sha256:aaa", "sha256:bbb"]);
        assert_eq!(
            delete_image(&sock, "sha256:aaa", Duration::from_secs(2))
                .await
                .unwrap(),
            StatusCode::OK
        );
        assert_eq!(
            delete_image(&sock, "sha256:missing", Duration::from_secs(2))
                .await
                .unwrap(),
            StatusCode::NOT_FOUND
        );
        assert!(inspect_container(&sock, "err", Duration::from_secs(2))
            .await
            .is_err());
        assert!(delete_image(&sock, "sha256:err", Duration::from_secs(2))
            .await
            .is_err());
        let too_big = request_bounded(&sock, Method::GET, "/containers/c1/json", None, 4)
            .await
            .unwrap_err();
        assert_eq!(too_big.kind(), std::io::ErrorKind::FileTooLarge);
        task.abort();

        let (_dir2, err_sock, task2) = spawn_mock_socket(|_| {
            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .body(Full::new(Bytes::from_static(b"boom")))
                .unwrap()
        })
        .await;
        assert!(dangling_image_ids(&err_sock, Duration::from_secs(2))
            .await
            .is_err());
        task2.abort();
    });
}

#[test]
fn resolve_socket_path_honors_env_precedence() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let sock = dir.path().join("podman").join(concat!("podman", ".sock"));
    std::fs::create_dir_all(sock.parent().unwrap()).unwrap();
    std::fs::write(&sock, b"").unwrap();
    let sock_str = sock.to_string_lossy().into_owned();
    let dir_str = dir.path().to_string_lossy().into_owned();
    let host_var = concat!("DOCKER", "_HOST");

    assert_eq!(
        resolve_socket_path_with(|k| (k == "WRQ_CONTAINER_SOCKET").then(|| sock_str.clone())),
        Some(sock.clone())
    );
    assert_eq!(
        resolve_socket_path_with(|k| match k {
            "WRQ_CGROUP_ROOT" => Some("/host-cgroup".to_owned()),
            k if k == host_var => Some(format!("unix://{sock_str}")),
            _ => None,
        }),
        Some(sock.clone())
    );
    assert_eq!(
        resolve_socket_path_with(|k| (k == host_var).then(|| format!("unix://{sock_str}"))),
        Some(sock.clone())
    );
    assert_eq!(
        resolve_socket_path_with(|k| (k == host_var).then(|| "tcp://127.0.0.1:2375".to_owned())),
        None
    );
    let _ = resolve_socket_path_with(|k| (k == "XDG_RUNTIME_DIR").then(|| dir_str.clone()));
}

#[test]
fn pod_lifecycle_helpers_speak_libpod_rest_api() {
    crate::block_on_io(async {
        let (_dir, sock, task) = spawn_mock_socket(|req| {
            let path = req.uri().path();
            match (req.method(), path) {
                (&Method::POST, "/v5.0.0/libpod/pods/create") => Response::builder()
                    .status(StatusCode::CREATED)
                    .body(Full::new(Bytes::from_static(br#"{"Id":"pod-1"}"#)))
                    .unwrap(),
                (&Method::GET, "/v5.0.0/libpod/pods/p1/json") => Response::builder()
                    .status(StatusCode::OK)
                    .body(Full::new(Bytes::from_static(
                        br#"{"CgroupPath":"/user.slice/libpod-pod-p1.slice"}"#,
                    )))
                    .unwrap(),
                (&Method::GET, "/v5.0.0/libpod/pods/p2/json") => Response::builder()
                    .status(StatusCode::OK)
                    .body(Full::new(Bytes::from_static(
                        br#"{"CgroupParent":"libpod-pod-p2.slice"}"#,
                    )))
                    .unwrap(),
                (&Method::GET, "/v5.0.0/libpod/pods/empty/json") => Response::builder()
                    .status(StatusCode::OK)
                    .body(Full::new(Bytes::from_static(br#"{}"#)))
                    .unwrap(),
                (&Method::POST, "/v5.0.0/libpod/pods/p1/kill")
                | (&Method::DELETE, "/v5.0.0/libpod/pods/p1") => Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
                (&Method::POST, "/v5.0.0/libpod/pods/gone/kill")
                | (&Method::DELETE, "/v5.0.0/libpod/pods/gone") => Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
                _ => Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .body(Full::new(Bytes::from_static(b"boom")))
                    .unwrap(),
            }
        })
        .await;

        let bound = Duration::from_secs(2);
        assert_eq!(
            create_pod(&sock, "p1", Some(4), Some(1024), bound)
                .await
                .unwrap(),
            Some("/user.slice/libpod-pod-p1.slice".to_owned())
        );
        assert_eq!(
            inspect_pod_cgroup(&sock, "p2", bound).await.unwrap(),
            "libpod-pod-p2.slice"
        );
        assert!(inspect_pod_cgroup(&sock, "empty", bound).await.is_err());
        assert!(inspect_pod_cgroup(&sock, "err", bound).await.is_err());
        kill_pod(&sock, "p1", bound).await.unwrap();
        kill_pod(&sock, "gone", bound).await.unwrap();
        assert!(kill_pod(&sock, "err", bound).await.is_err());
        remove_pod(&sock, "p1", bound).await.unwrap();
        remove_pod(&sock, "gone", bound).await.unwrap();
        assert!(remove_pod(&sock, "err", bound).await.is_err());
        task.abort();

        // Docker Engine (404 on /libpod/pods/create) falls back cleanly to None.
        let (_dir2, docker_sock, task2) = spawn_mock_socket(|_| {
            Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Full::new(Bytes::from_static(b"not found")))
                .unwrap()
        })
        .await;
        assert_eq!(
            create_pod(&docker_sock, "p1", None, None, bound)
                .await
                .unwrap(),
            None
        );
        task2.abort();

        // Engine 500 on create surfaces an error.
        let (_dir3, err_sock, task3) = spawn_mock_socket(|_| {
            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .body(Full::new(Bytes::from_static(b"fail")))
                .unwrap()
        })
        .await;
        assert!(create_pod(&err_sock, "p1", Some(2), None, bound)
            .await
            .is_err());
        task3.abort();
    });
}
