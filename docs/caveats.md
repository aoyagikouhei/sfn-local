# Caveats

Known differences from the real Step Functions.

- Only the operations and ASL features listed in [api.md](api.md) and [asl.md](asl.md) exist.
- State machines and executions are kept in memory only.
- `STANDARD` and `EXPRESS` state machines behave the same way (as `STANDARD`).
- Responses omit fields sfn-local does not track: `DescribeExecution` has no `inputDetails`, `outputDetails` or
  `redriveCount`; `DescribeStateMachine` has no `loggingConfiguration` or `tracingConfiguration`.
- The `lambda:invoke` result has no `SdkHttpMetadata` or `SdkResponseMetadata`.
- `ListStateMachines` does not page and returns state machines in name order (the real order is not measured).
- Messages inside `InvalidExecutionInput` and `InvalidDefinition` come from sfn-local's own parser and differ from the real ones.
- Measured on the real service on 2026-12-22 and still different in sfn-local:
  - a `Choice` state with no match and no `Default` fails with `States.Runtime` on the real service, not `States.NoChoiceMatched`;
  - an index past the end of an array (`$.a[0]` on `[]`) gives `null` in `Parameters` on the real service, not an error;
  - the causes of path errors differ (the real ones start with `An error occurred while executing the state '...'`);
  - unknown fields in a `Choice` state are rejected by the real service and ignored by sfn-local;
  - the real service keeps object keys in input order, while sfn-local sorts them;
  - some numbers in outputs are written differently: `1.0E21`, `100000000000000000000` and `0` (from `-0`) on the real
    service are `1e+21`, `1e+20` and `-0.0` in sfn-local;
  - `$$.State.RetryCount` does not exist in a `Pass` state on the real service, and `$$.Execution.RedriveCount` does not
    exist in sfn-local.
- There is no 25,000-event limit on an execution, so a loop that never ends runs forever unless the definition has `TimeoutSeconds`.
- Not measured on the real service, so sfn-local follows the documentation or the same protocol elsewhere:
  `CreateStateMachine` validation order and messages, `SerializationException` for unreadable bodies,
  `UnknownOperationException`, the Lambda error names for non-function failures (`Lambda.ServiceException`,
  `Lambda.SdkClientException`), and not applying `OutputPath` when a `Catch` transitions.
