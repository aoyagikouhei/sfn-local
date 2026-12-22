# Running inside a Rust test

`sfn_local::Server` starts sfn-local in the current process, so `cargo test` needs no other container.
The crate is not on crates.io; use it as a git dependency:

```toml
[dev-dependencies]
sfn-local = { git = "https://github.com/aoyagikouhei/sfn-local.git", rev = "<commit>" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
aws-sdk-sfn = "1"
```

```rust
use aws_sdk_sfn::config::{BehaviorVersion, Credentials, Region};
use sfn_local::Server;
use sfn_local::config::Config;

#[tokio::test]
async fn runs_my_state_machine() {
    let mut config = Config::default();
    config.bind_address = "127.0.0.1:0".into(); // any free port
    config.state_machines_dir = Some("./state-machines".into());
    config.lambda_endpoint = Some("http://localhost:9000".into());
    let server = Server::start(config).await.unwrap();

    let client = aws_sdk_sfn::Client::from_conf(
        aws_sdk_sfn::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            .credentials_provider(Credentials::new("test", "test", None, None, "test"))
            .endpoint_url(server.url())
            .build(),
    );
    client
        .start_execution()
        .state_machine_arn(&server.state_machine_arns()[0])
        .input(r#"{"n": 1}"#)
        .send()
        .await
        .unwrap();
    // ... wait with describe_execution

    server.stop().await;
}
```

## Server

- `Server::start(config)` returns once the server is listening. It returns the reason as a `String` if a setting is
  invalid, the address cannot be bound, or a definition cannot be loaded.
- `addr()` and `url()` give the address actually bound. `state_machine_arns()` lists the state machines loaded from
  `state_machines_dir`, in name order.
- `stop().await` closes the listener and its connections, aborts running executions, and waits until they are gone.
  Dropping the `Server` does the same without waiting. A Lambda invocation that has already been sent is not cancelled
  on the Lambda side.
- `stop()` still answers a request it is receiving, for up to 1 second. After that it closes the remaining connections
  without a response: clients that never finish sending a request or never read the response, and requests that take
  longer than that to process. The limit is an estimate (a local request normally takes milliseconds) and is not
  configurable. It applies after dropping the `Server` too, so running executions can go on for up to 1 second if such a
  connection is open.
- Each `Server` has its own state machines and executions.

sfn-local enables the `preserve_order` feature of `serde_json`. Cargo unifies features, so `serde_json::Value` in your
tests keeps the insertion order of object keys too.

Start one server per test. The server runs on the tokio runtime that called `start`, and `#[tokio::test]` creates a runtime
for each test, so a server kept in a `static` stops working when the test that started it ends. For the same reason, a
blocking call (for example running the AWS CLI with `std::process::Command`) needs
`#[tokio::test(flavor = "multi_thread")]`; on the default single-threaded runtime the server cannot answer it.

## Config

Start from `Config::default()` and assign the fields you need. The fields are the settings in
[configuration.md](configuration.md), with the same defaults except `log`; environment variables are not read. The default address has a
fixed port (`0.0.0.0:8083`), so set `bind_address` to `127.0.0.1:0` when tests run in parallel. `Config` is
`#[non_exhaustive]`: new settings do not break this code.

To test a definition with long waits, set `wait_time_scale` (see [Wait time scale](configuration.md#wait-time-scale)).

Set `log` to `true` to write the [execution log](configuration.md#execution-log) to stderr. It is `false` by default, and then nothing is
written. The output does not go through the capture of `cargo test`, so it also appears for tests that pass.

`Config::from_env()` reads the environment variables like the binary does, except that the execution log stays off unless
`SFN_LOCAL_LOG` is `on`.
