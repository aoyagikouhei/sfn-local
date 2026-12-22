# Configuration

The binary reads all settings from environment variables. An empty value stops startup. To set them from Rust code instead,
see [embedding.md](embedding.md).

| Variable | Default | Description |
|---|---|---|
| `SFN_LOCAL_BIND` | `0.0.0.0:8083` | Address to listen on. |
| `SFN_LOCAL_REGION` | `us-east-1` | Region in state machine ARNs. |
| `SFN_LOCAL_ACCOUNT_ID` | `123456789012` | Account ID in state machine ARNs (digits only). |
| `SFN_LOCAL_STATE_MACHINES_DIR` | none | Directory of `<name>.asl.json` files registered as state machines at startup. Other files are ignored. |
| `SFN_LOCAL_LAMBDA_ENDPOINT` | none | Lambda Invoke API endpoint (`http://` only). Without it, Lambda tasks fail with `Lambda.SdkClientException`. |
| `SFN_LOCAL_LAMBDA_FUNCTION_MAP` | none | Lambda function names to replace, as `<name in the definition>=<local name>` separated by commas. See [below](#lambda-function-names). |
| `SFN_LOCAL_WAIT_TIME_SCALE` | `1` | Factor applied to `Wait` and `Retry` delays. See [below](#wait-time-scale). |
| `SFN_LOCAL_LOG` | `on` | `on` or `off`: whether to log what executions do. See [below](#execution-log). |

State machines loaded from the directory are `STANDARD` with the role `arn:aws:iam::<account>:role/sfn-local`.
If any file cannot be loaded (invalid or unsupported definition, name that is not a valid state machine name), sfn-local
prints the reason and exits with status 1.

## Health check

`sfn-local healthcheck` sends one `ListStateMachines` request to the sfn-local running on the same host or in the same container.
It exits with status 0 if the response is 200. Otherwise it prints the reason to stderr and exits with status 1.

The Docker image runs it as its `HEALTHCHECK`, so `condition: service_healthy` works without a `healthcheck` of your own:

```yaml
services:
  app:
    depends_on:
      sfn:
        condition: service_healthy
```

- The address comes from `SFN_LOCAL_BIND`, the only variable it reads. `0.0.0.0` and `[::]` are replaced with `127.0.0.1`.
  It cannot find the port if `SFN_LOCAL_BIND` has port 0.
- It gives up after 3 seconds without a response.
- State machines in `SFN_LOCAL_STATE_MACHINES_DIR` are already loaded when it succeeds. The Lambda endpoint is not checked.
- The image is checked every second for the first 30 seconds until it is healthy, then every 5 seconds. Docker Engine before 25 has no
  separate interval for the start, so there the first check runs after 5 seconds.
- Building the image from source needs Docker Engine 25 or later (Dockerfile syntax 1.6, for `HEALTHCHECK --start-interval`).

`healthcheck` is the only argument sfn-local takes. Any other argument stops it with status 1.

## Lambda function names

Definitions usually contain the deployed function name or ARN, while a local runtime registers another name
(`cargo lambda watch` uses the binary name). Map one to the other instead of editing the definition:

```bash
SFN_LOCAL_LAMBDA_FUNCTION_MAP=prod-worker=worker,prod-notifier=notifier
```

- The left side is compared with the function name taken from a plain name, a full ARN or a partial ARN, and must match exactly.
  A version or alias is kept as `?Qualifier=`. This applies to `lambda:invoke` and to a function ARN used as `Resource`.
- A name that is not in the map is invoked as it is. A replaced name is not looked up again.
- Both sides are function names: letters, digits, `-` and `_` only, without spaces, ARNs or qualifiers. Anything else, an
  empty entry (such as a trailing comma) or a name listed twice on the left stops startup.

## Wait time scale

To run a definition with long waits quickly in a test, make the waits shorter without editing the definition:

```bash
SFN_LOCAL_WAIT_TIME_SCALE=0.01   # a 300-second Wait takes 3 seconds
```

- The factor applies to the seconds of a `Wait` state and to the delay before each `Retry` (after `BackoffRate` and
  `MaxDelaySeconds`), including those inside a `Map`.
- It does not apply to `TimeoutSeconds`, neither at the top level nor in a Task, because Lambda functions do not run any faster.
  With a factor below 1, an execution that would time out on the real service because of its waits may therefore succeed.
  With a factor above 1, the opposite can happen.
- It must be a finite number greater than 0. Anything else stops startup.

## State machine ARNs

To use ARNs that match another environment, set the region and account ID to the values in those ARNs.

## Local Lambda endpoint

These are properties of the endpoint behind `SFN_LOCAL_LAMBDA_ENDPOINT`, but they can look like problems in sfn-local.

### Parallel calls with `cargo lambda watch`

By default `cargo lambda watch` handles the calls to one function one at a time. To call a function in parallel from a `Map`, set
`--concurrency` to at least the `MaxConcurrency` of the definition:

```bash
cargo lambda watch --concurrency 5   # for a Map with "MaxConcurrency": 5
```

- Measured on 2026-12-23 with cargo-lambda 1.9.2, sending 5 calls at once to a function that takes 3 seconds (one run each):
  by default they finished after 3.0, 6.0, 9.0, 12.0 and 15.0 seconds; with `--concurrency 5` all of them took 3.0 to 3.3 seconds.
- The limit is per function: different functions run in parallel even by default.
- With `--concurrency 5`, 5 processes of the function are started.
- What happens to calls above the limit was not measured.

### A delay of about 40 ms with your own fake Lambda

If a fake Lambda endpoint of your own writes the response headers and the body separately, a call is sometimes delayed by
about 40 to 60 ms. Write them in one call to avoid it.

- Measured on 2026-12-23 with sfn-local 0.1.0 and Python's `http.server`, running the same scenario 3 times each way: calling
  `wfile.write()` after `end_headers()` added 0.04 to 0.06 seconds to the measured intervals, and writing everything together did not.
- The likely cause is Nagle's algorithm combined with delayed ACK (the packets were not inspected).

## Execution log

sfn-local writes one line to stderr for each thing that happens in an execution. Set `SFN_LOCAL_LOG=off` to stop it.

```
2026-12-23T06:35:16.789Z ExecutionStarted execution=orders:run-1
2026-12-23T06:35:16.790Z StateEntered execution=orders:run-1 state="Each" type=Map
2026-12-23T06:35:16.790Z StateEntered execution=orders:run-1 child="Each[3]" state="Work" type=Task
2026-12-23T06:35:16.802Z LambdaFailed execution=orders:run-1 child="Each[3]" state="Work" function="worker" ms=12 error="Boom" cause="{\"errorType\":\"Boom\"}"
2026-12-23T06:35:16.802Z Retrying execution=orders:run-1 child="Each[3]" state="Work" retry=1 delay_seconds=2.0 error="Boom"
```

| Event | Fields after `execution` and `child` |
|---|---|
| `ExecutionStarted`, `ExecutionSucceeded`, `ExecutionTimedOut` | none |
| `ExecutionFailed`, `ExecutionAborted` | `error`, `cause` |
| `StateEntered` | `state`, `type` |
| `LambdaSucceeded`, `LambdaFailed` | `state`, `function` (as written in the definition, before `SFN_LOCAL_LAMBDA_FUNCTION_MAP`), `ms`, and `error` and `cause` of a failure |
| `Retrying` | `state`, `retry` (1 for the first retry), `delay_seconds` (after `SFN_LOCAL_WAIT_TIME_SCALE`), `error` |
| `Caught` | `state`, `next`, `error` |
| `MapChildFailed` | `error`, `cause` |

- `execution` is `<state machine name>:<execution name>`. `child` is the Map state and the index of the item, from 0; for a Map inside a
  Map it is like `Outer[1]/Inner[0]`.
- Values in quotes are JSON strings, so a line break inside a `cause` does not break the line. `error` and `cause` are left out if there is none.
- Inputs, outputs and payloads are not logged. Where sfn-local quotes the input in a `cause` of its own (for example when a path does not
  resolve), the log has `(omitted)` instead; the API and the history return the full text. A `cause` returned by a function or written by a
  `Fail` state is logged as it is, and so is a function name read from the input.
- An execution that is still running when sfn-local exits has no line for its end.
- If you start sfn-local with stderr connected to a pipe, keep reading the pipe or set `SFN_LOCAL_LOG=off`. When the pipe is
  full, executions stop and API calls get no response until it is read.
