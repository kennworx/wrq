use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream as Client;
use std::thread;
use std::time::Duration;

include!("container_api_proxy_tests/socket_forwarding.rs");
include!("container_api_proxy_tests/create_policy.rs");
include!("container_api_proxy_tests/placement.rs");
include!("container_api_proxy_tests/upgrades.rs");
include!("container_api_proxy_tests/paths_and_policy.rs");
