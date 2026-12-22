# Changelog

## [Unreleased]

- Add the server skeleton: `POST /` dispatch by `X-Amz-Target` ([docs/api.md](docs/api.md)).
- Add `CreateStateMachine`, `DescribeStateMachine`, `ListStateMachines`, `StartExecution` and `DescribeExecution` ([docs/api.md](docs/api.md)).
- Run ASL definitions with Task (Lambda), Pass, Succeed and Fail states, paths, Retry, Catch and timeouts ([docs/asl.md](docs/asl.md)).
- Load state machines from `SFN_LOCAL_STATE_MACHINES_DIR` at startup ([docs/configuration.md](docs/configuration.md)).
- License sfn-local under the [MIT License](LICENSE).
- Add `sfn_local::Server`, which runs the server inside a Rust process such as a test ([docs/embedding.md](docs/embedding.md)).
- **Breaking:** remove the public `sfn_local::router()` (use `Server`), and make `Config` `#[non_exhaustive]` with a `Default`.
- The startup line shows the address actually bound, and a bind failure is reported as a plain one-line reason.
