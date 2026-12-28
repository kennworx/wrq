use super::{request, wait_for, Fixture, EOF, ORDINARY};
use crate::replay_http;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{atomic::Ordering, mpsc, Arc},
    time::{Duration, Instant},
};

const DATA: &str = "/api/v1/client/replay?id=job-1&seq=4096&offset=0&attempt=1";

// Keep the shared fixtures and test names in this module.
include!("replay_listener_tests/lifecycle_and_pipeline.rs");
include!("replay_listener_tests/client_controls.rs");
include!("replay_listener_tests/client_wait.rs");
include!("replay_listener_tests/series_and_runs.rs");
include!("replay_listener_tests/status_and_list.rs");
include!("replay_listener_tests/published_reads.rs");
include!("replay_listener_tests/replay_wire_and_costs.rs");
