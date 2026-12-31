//! `wrq hosts` uses the generated HTTP hosts operation.
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;

#[test]
fn hosts_command_reads_http_and_prints_text_and_json() {
    let body = r#"[{"host":"host","topology_source":"sysfs","topology":[{"id":0,"kind":"efficiency","core_id":0,"siblings":[0]}],"tla_cpus":[],"general_cpus":[0],"cpus":[],"free_cpus":[0],"disk":[],"tests_pool":null,"free_memory_mib":1,"usable_memory_mib":1,"state":"up","running":[],"frozen":[],"waiting":[]}]"#;
    let status_body = r#"{"recovering":null,"queue_hold":null,"version":"0.1.0","usage":null,"peer_queues":[{"peer_id":"peer-1","peer_name":"friend-lab","stale":false,"last_fresh_ms":1000,"entries":[{"entry_id":"e1","project":"https://github.com/martynovs/wrq","job_name":"gate","branch":"main","kind":"container","platform":"linux/amd64","cpus":4,"memory_mib":4096,"timeout_secs":1800,"wait_secs":25}]}]}"#;
    for json in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let thread = std::thread::spawn(move || {
            let expected = if json { 1 } else { 2 };
            for _ in 0..expected {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 4096];
                let n = stream.read(&mut request).unwrap();
                let text = std::str::from_utf8(&request[..n]).unwrap();
                let resp = if text.starts_with("GET /api/v1/hosts ") {
                    body
                } else {
                    assert!(text.starts_with("GET /api/v1/status "));
                    status_body
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp.len(),
                    resp
                )
                .unwrap();
            }
        });
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_wrq"));
        cmd.env("WRQ_URL", format!("http://{addr}")).arg("hosts");
        if json {
            cmd.arg("--json");
        }
        let output = cmd.output().unwrap();
        thread.join().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if json {
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
                serde_json::from_str::<serde_json::Value>(body).unwrap()
            );
        } else {
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                "host (sysfs)\n  efficiency 0\n  general 0 (efficiency)\n  tla none\n  disk: not configured\n  state volume: unknown\npeer friend-lab (fresh, 1 queued)\n  https://github.com/martynovs/wrq gate (main) container linux/amd64 4c 4096MiB cap=1800s wait=25s\n"
            );
        }
    }
}
