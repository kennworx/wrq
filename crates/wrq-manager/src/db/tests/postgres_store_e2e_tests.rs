//! Exercise PostgreSQL's own catalog and search path on a disposable local engine.
//! The `just e2e` Docker shim adds the run, creation time and managed labels.

use super::{PgExecutor, PgWireClient, PostgresConfig, PostgresStore};
use std::{process::Command, time::Duration};

struct Container(String);

impl Drop for Container {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-fv", &self.0]).status();
    }
}

fn docker(args: &[&str]) -> String {
    let output = Command::new("docker").args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

// r[verify storage.postgres-compatibility]
#[test]
fn postgres_refuses_a_ledger_shadowed_by_the_search_path() {
    let context = std::env::var("WRQ_TEST_DOCKER_CONTEXT").expect("use just e2e");
    assert!(!context.is_empty());
    assert_eq!(std::env::var("WRQ_E2E_DOCKER_READY").as_deref(), Ok("1"));
    assert_eq!(std::env::var("DOCKER_CONTEXT").unwrap(), context);
    let database = format!("wrq_{}", uuid::Uuid::new_v4().simple());
    let password = uuid::Uuid::new_v4().to_string();
    let container = Container(docker(&[
        "run",
        "--rm",
        "-d",
        "--label",
        "wrq.component=test",
        "--label",
        "wrq.test=postgres-store",
        "--label",
        &format!("wrq.test.id={database}"),
        "-p",
        "127.0.0.1::5432",
        "--tmpfs",
        "/var/lib/postgresql/data",
        "-e",
        &format!("POSTGRES_DB={database}"),
        "-e",
        "POSTGRES_HOST_AUTH_METHOD=password",
        "-e",
        &format!("POSTGRES_PASSWORD={password}"),
        "mirror.gcr.io/library/postgres:17-alpine",
    ]));
    let address = docker(&["port", &container.0, "5432/tcp"]);
    let config = PostgresConfig {
        host: "127.0.0.1".into(),
        port: address.strip_prefix("127.0.0.1:").unwrap().parse().unwrap(),
        user: "postgres".into(),
        password: Some(password),
        database,
    };
    let client = (0..100)
        .find_map(|_| {
            let client = PgWireClient::connect(&config).ok();
            if client.is_none() {
                wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
            }
            client
        })
        .expect("Postgres did not start");
    client.execute("CREATE SCHEMA owning", &[]).unwrap();
    client.execute("CREATE SCHEMA other", &[]).unwrap();
    client
        .execute(
            "CREATE TABLE other.ledger_state (id BIGINT PRIMARY KEY)",
            &[],
        )
        .unwrap();
    client
        .execute("SET search_path TO owning, other", &[])
        .unwrap();
    let error = PostgresStore::open(client).err().unwrap();
    assert!(error.to_string().contains("use a fresh database"));

    let client = PgWireClient::connect(&config).unwrap();
    client.execute("SET search_path TO owning", &[]).unwrap();
    client
        .execute(
            "CREATE TEMP TABLE wrq_state (id INTEGER PRIMARY KEY, json TEXT)",
            &[],
        )
        .unwrap();
    let error = PostgresStore::open(client).err().unwrap();
    assert!(error.to_string().contains("use a fresh database"));

    let client = PgWireClient::connect(&config).unwrap();
    client.execute("SET search_path TO owning", &[]).unwrap();
    PostgresStore::open(client).unwrap();
}
