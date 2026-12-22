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

State machines loaded from the directory are `STANDARD` with the role `arn:aws:iam::<account>:role/sfn-local`.
If any file cannot be loaded (invalid or unsupported definition, name that is not a valid state machine name), sfn-local
prints the reason and exits with status 1.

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
