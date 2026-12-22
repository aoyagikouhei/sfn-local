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

## State machine ARNs

To use ARNs that match another environment, set the region and account ID to the values in those ARNs.
