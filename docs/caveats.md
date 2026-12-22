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
- Measured on the real service on 2026-12-22 and still different in sfn-local. To be fixed:
  - a `Choice` state with no match and no `Default` fails with `States.Runtime` on the real service, not
    `States.NoChoiceMatched` ([#29](https://github.com/aoyagikouhei/sfn-local/issues/29));
  - an index past the end of an array (`$.a[0]` on `[]`) gives `null` in `Parameters` on the real service, not an error ([#29](https://github.com/aoyagikouhei/sfn-local/issues/29));
  - unknown fields in a `Choice` state are rejected by the real service and ignored by sfn-local ([#29](https://github.com/aoyagikouhei/sfn-local/issues/29));
  - the real service keeps object keys in input order, while sfn-local sorts them ([#29](https://github.com/aoyagikouhei/sfn-local/issues/29));
  - the cause for an unresolved `Variable` has a different text ([#29](https://github.com/aoyagikouhei/sfn-local/issues/29)), and causes of path errors have no
    `An error occurred while executing the state ...` prefix ([#28](https://github.com/aoyagikouhei/sfn-local/issues/28)).
- Also measured on 2026-12-22, with no plan to change sfn-local:
  - some numbers in outputs and causes are written differently: `1.0E21`, `100000000000000000000` and `0` (from `-0`) on the real
    service are `1e+21`, `1e+20` and `-0.0` in sfn-local;
  - for a rejected definition, the real service lists every error and writes positions as `Choices[0]`; sfn-local reports
    the first error and writes `Choices/0`;
  - `$$.State.RetryCount` does not exist in a `Pass` state on the real service, and `$$.Execution.RedriveCount` does not
    exist in sfn-local.
- There is no 25,000-event limit on an execution, so a loop that never ends runs forever unless the definition has `TimeoutSeconds`.
- Not measured on the real service, so sfn-local follows the documentation or the same protocol elsewhere:
  `CreateStateMachine` validation order and messages, `SerializationException` for unreadable bodies,
  `UnknownOperationException`, the Lambda error names for non-function failures (`Lambda.ServiceException`,
  `Lambda.SdkClientException`), not applying `OutputPath` when a `Catch` transitions,
  and which elements make a [JSONPath filter](asl.md#filters) fail with a type error.
- The `cause` of `States.Runtime` has no `An error occurred while executing the state '<name>' (entered at the event id #<n>).`
  prefix ([#28](https://github.com/aoyagikouhei/sfn-local/issues/28)). Where it prints the input or a value from it, it does so
  without spaces and with the keys sorted.
- Not measured for `Wait`: the messages for having none or several of `Seconds`, `SecondsPath`, `Timestamp` and `TimestampPath`
  or a field it cannot have, whether `SecondsPath` may use `$$`, and combining `SecondsPath` with `InputPath`.
