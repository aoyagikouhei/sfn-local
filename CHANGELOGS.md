# Changelog

## [Unreleased]

## [0.1.1] - 2026-12-23

- Document how to call a `cargo lambda watch` function in parallel, and why your own fake Lambda can respond about 40 ms late ([docs/configuration.md](docs/configuration.md#local-lambda-endpoint)).
- Log what executions do (start and end, states, Lambda calls, retries, catches, failed Map children) to stderr, one line each. On by default in the binary and the Docker image; turn it off with `SFN_LOCAL_LOG=off` ([docs/configuration.md](docs/configuration.md#execution-log)).
- With an embedded `Server`, the log is off unless `Config::log` is set. The failure of a child of a `DISTRIBUTED` Map, always written to stderr before, is now part of this log as `MapChildFailed` ([docs/embedding.md](docs/embedding.md#config)).
- Add `sfn-local healthcheck` and use it as the `HEALTHCHECK` of the Docker image, so that `condition: service_healthy` works in Compose. Building the image now needs Docker Engine 25 or later ([docs/configuration.md](docs/configuration.md#health-check)).
- **Breaking:** the binary stops with an error on unknown arguments instead of ignoring them.

## [0.1.0] - 2026-12-23

- Add the server skeleton: `POST /` dispatch by `X-Amz-Target` ([docs/api.md](docs/api.md)).
- Add `CreateStateMachine`, `DescribeStateMachine`, `ListStateMachines`, `StartExecution` and `DescribeExecution` ([docs/api.md](docs/api.md)).
- Run ASL definitions with Task (Lambda), Pass, Succeed and Fail states, paths, Retry, Catch and timeouts ([docs/asl.md](docs/asl.md)).
- Load state machines from `SFN_LOCAL_STATE_MACHINES_DIR` at startup ([docs/configuration.md](docs/configuration.md)).
- License sfn-local under the [MIT License](LICENSE).
- Add `sfn_local::Server`, which runs the server inside a Rust process such as a test ([docs/embedding.md](docs/embedding.md)).
- **Breaking:** remove the public `sfn_local::router()` (use `Server`), and make `Config` `#[non_exhaustive]` with a `Default`.
- The startup line shows the address actually bound, and a bind failure is reported as a plain one-line reason.
- Run Choice states with `StringEquals`, `IsPresent` and `Default` ([docs/asl.md](docs/asl.md#choice)).
- Resolve the context object (`$$`) in `InputPath` and `OutputPath` of every state instead of failing with `States.Runtime`.
- Let `TimeoutSeconds` stop loops that never wait, and reject JSONPath functions such as `$.a.length()` when loading.
- Select array elements with a JSONPath filter (`$.results[?(@.status=='failed')]`) in `Parameters` and `ResultSelector` ([docs/asl.md](docs/asl.md#filters)).
- Reject unsupported paths in `Parameters`, `ResultSelector`, `InputPath` and `OutputPath` with `UNSUPPORTED_BY_SFN_LOCAL:` instead of `SCHEMA_VALIDATION_FAILED:`.
- Match the real `cause` when a path in `Parameters` or `ResultSelector` does not resolve.
- Run Wait states with `Seconds` and `SecondsPath` ([docs/asl.md](docs/asl.md#wait)).
- Replace Lambda function names from the definition with local ones using `SFN_LOCAL_LAMBDA_FUNCTION_MAP` ([docs/configuration.md](docs/configuration.md#lambda-function-names)).
- Publish `linux/amd64` and `linux/arm64` images to Docker Hub as `aoyagikouhei/sfn-local` when a version tag is pushed ([README.md](README.md#quick-start)).
- Match the real service (measured 2026-12-22): a `Choice` with no match and no `Default` fails with `States.Runtime` instead of `States.NoChoiceMatched`, and the `cause` for an unresolved `Variable` has the real text.
- Reject unknown fields in a `Choice` state instead of ignoring them.
- In `Parameters` and `ResultSelector`, an index past the end of an array gives `null` instead of failing.
- Keep object keys in input order instead of sorting them. This enables `preserve_order` of `serde_json`, also in a crate that embeds sfn-local ([docs/embedding.md](docs/embedding.md)).
- Stop at once with exit status 0 on `SIGTERM` (`docker stop`) and `SIGINT` (Ctrl-C), without waiting for running executions.
- Read `Error` and `Cause` of a `Fail` state from the input with `ErrorPath` and `CausePath` ([docs/asl.md](docs/asl.md#fail)).
- Add the intrinsic function `States.JsonToString` in `Parameters`, `ResultSelector`, `ErrorPath` and `CausePath` ([docs/asl.md](docs/asl.md#statesjsontostring)).
- When a `$$` path in `Parameters` or `ResultSelector` does not resolve, the `cause` shows the context object instead of the input, as on the real service.
- Add `ListExecutions` with `statusFilter` and paging, newest first ([docs/api.md](docs/api.md#listexecutions)).
- Match the real filter: only a number gives the type error (`null`, a boolean, an object or an array just does not match), and a path before the filter that breaks at a `null` or a string fails instead of giving `[]` ([docs/asl.md](docs/asl.md#filters)).
- Run Map states in `DISTRIBUTED` mode with `STANDARD` children, including `ItemSelector`, `MaxConcurrency`, `Retry` and `Catch` ([docs/asl.md](docs/asl.md#map)).
- Reject a definition that uses the same state name twice, including inside `ItemProcessor`.
- Reject several names in one bracket (`$['a','b']`) when loading instead of reading them as a single field name.
- Match the real service (measured 2026-12-22): a Task that times out has no `cause` (a `Catch` receives `"Cause": ""`), and the `cause` of a failed `lambda:invoke` function is JSON without spaces.
- Match the real messages for a `Wait` state with none or several of its four fields, or with a path of a measured wrong shape (`$$...`, `s`, `$.a[*]`).
- Shorten (or lengthen) `Wait` and `Retry` delays with `SFN_LOCAL_WAIT_TIME_SCALE`; `TimeoutSeconds` is not scaled ([docs/configuration.md](docs/configuration.md#wait-time-scale)).
- Fix an execution staying `RUNNING` forever, ignoring `TimeoutSeconds`, when the `BackoffRate` of a `Retry` grew the delay beyond what sfn-local could represent.
- Add `StopExecution`: the execution becomes `ABORTED`, its waits, `Map` children and retries stop, and no new Lambda invocation starts ([docs/api.md](docs/api.md#stopexecution)).
- Fix `Server::stop` never returning, and executions running on after dropping the `Server`, while a client keeps an unfinished request open; such connections are closed after 1 second ([docs/embedding.md](docs/embedding.md#server)).
- Run Map states in `INLINE` mode (also when `Mode` is omitted), including the older `Iterator` and `Parameters` ([docs/asl.md](docs/asl.md#map)).
- Add `GetExecutionHistory` with the event order and details measured on the real service, `reverseOrder`, paging and `includeExecutionData` ([docs/api.md](docs/api.md#getexecutionhistory)).
- Start the `cause` of `States.Runtime` with `An error occurred while executing the state '<name>' (entered at the event id #<n>).`, and match the real text for an unresolved `InputPath` or `OutputPath` ([docs/asl.md](docs/asl.md#path-errors)).
- Write the keys of `$$.Execution` in the real order (`StartTime` before `Name`).

[Unreleased]: https://github.com/aoyagikouhei/sfn-local/compare/v0.1.1...HEAD
[0.1.1]: https://github.com/aoyagikouhei/sfn-local/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/aoyagikouhei/sfn-local/releases/tag/v0.1.0
