# Caveats

Known differences from the real Step Functions.

- Only the operations and ASL features listed in [api.md](api.md) and [asl.md](asl.md) exist.
- State machines and executions are kept in memory only.
- `STANDARD` and `EXPRESS` state machines run the same way (as `STANDARD`), but `ListExecutions` rejects `EXPRESS` as the real
  service does.
- Responses omit fields sfn-local does not track: `DescribeExecution` has no `inputDetails`, `outputDetails` or
  `redriveCount`; `DescribeStateMachine` has no `loggingConfiguration` or `tracingConfiguration`.
- The `lambda:invoke` result has no `SdkHttpMetadata` or `SdkResponseMetadata`.
- `ListStateMachines` does not page and returns state machines in name order (the real order is not measured).
- Messages inside `InvalidExecutionInput` and `InvalidDefinition` come from sfn-local's own parser and differ from the real ones.
- Measured on the real service on 2026-12-22, with no plan to change sfn-local:
  - some numbers in outputs and causes are written differently: `1.0E21`, `100000000000000000000` and `0` (from `-0`) on the real
    service are `1e+21`, `1e+20` and `-0.0` in sfn-local. `States.JsonToString` writes the same numbers, so its text differs too
    (also `1.5E-7` and `1.5e-7`, and the real function keeps all the digits of `1.234567890123456789`);
  - for a rejected definition, the real service lists every error and writes positions as `Choices[0]`; sfn-local reports
    the first error and writes `Choices/0`;
  - `$$.State.RetryCount` does not exist in a `Pass` state on the real service, and `$$.Execution.RedriveCount` does not
    exist in sfn-local. In `$$.Execution`, `StartTime` comes before `Name` on the real service and last in sfn-local, which
    shows where the whole object is written, as in the `cause` for an unresolved `$$` path;
  - when the input passes through unchanged (for example `Wait` or `Succeed`), the real `output` keeps the spaces of the
    input string, while sfn-local always writes JSON without spaces. The `cause` of `States.Runtime` differs in the same way where
    it prints the input or a value from it.
- Measured on the real service on 2026-12-22 and still different in sfn-local:
  - `StopExecution` checks the execution ARN as the real service does, but `DescribeExecution` in sfn-local is less strict (the real
    `DescribeExecution` was not measured). For `StopExecution`, `InvalidArn` says what is wrong (`Resource type not valid in this
    context: stateMachine`) and also covers another service, another region or a missing execution name; another account is an
    `AccessDeniedException`; an empty or too long ARN is a `ValidationException`;
  - a field of the wrong type returns `com.amazon.coral.service#SerializationException` with a `Message`; in sfn-local only
    `ListExecutions`, `StopExecution` and `GetExecutionHistory` do so;
  - for a `Timestamp` that is not an RFC 3339 time, the real message says so; sfn-local rejects every `Timestamp` as unsupported;
  - the message for a state with neither `Next` nor `End`.
- There is no 25,000-event limit on an execution, so a loop that never ends runs forever unless the definition has `TimeoutSeconds`.
  Its history is kept in memory with the input and output of every state, so memory use keeps growing until the execution is
  stopped; the history of an ended execution stays until the server stops.
- Not measured on the real service, so sfn-local follows the documentation or the same protocol elsewhere:
  `CreateStateMachine` validation order and messages, `SerializationException` for a body that is not JSON,
  `UnknownOperationException`, the Lambda error names for non-function failures (`Lambda.ServiceException`,
  `Lambda.SdkClientException`), and not applying `OutputPath` when a `Catch` transitions.
- Not measured for the `cause` of `States.Runtime`:
  - whether it starts with the [prefix](asl.md#path-errors) when `ResultSelector`, `ItemSelector` or `ResultPath` (also the one in a
    `Catch`) fails, or when `FunctionName` is not a string. sfn-local adds it, because the only errors measured without it are those
    of `ItemsPath`. The text after the prefix is sfn-local's own for `ResultPath` and `FunctionName`;
  - an unresolved `InputPath` or `OutputPath` with more than one step, an index or `$$`. For `$.a.b[0]` sfn-local writes
    `Invalid path '$.a.b[0]' : No results for path: $['a']['b'][0]`, and `$$['a']` for `$$.a`;
  - a `Fail` state or a function that itself uses the error name `States.Runtime`. sfn-local leaves its `cause` as it is.
- An index past the end of an array was measured only for `$.a[0]` on `[]` in `Parameters`. sfn-local also gives `null` for a
  non-empty array and in `ResultSelector` and `ItemSelector`, and fails when the path goes on after that index (`$.a[0].b`) or is used in
  `InputPath`, `OutputPath`, `ErrorPath`, `CausePath`, a `StringEquals` `Variable` or the argument of `States.JsonToString`.
- For the path before a [filter](asl.md#filters), only `$.a.b[?(...)]` with `a` missing, `null` or a string was measured.
  sfn-local treats the other shapes the same way: a missing field or an index past the end of an array gives `[]`, and any
  other value that cannot be followed (a number, a boolean, a field of an array, an index of a non-array) fails.
- Not measured: where a key that `ResultPath` overwrites ends up. sfn-local keeps it in place.
- Not measured for `Wait`: combining `SecondsPath` with `InputPath`, and the messages for paths that are not reference paths other
  than `$$...`, `s` and `$.a[*]` (sfn-local uses its own text).
- Not measured for a failed `lambda:invoke` function: the cause when the body has no `errorType` (sfn-local removes the spaces
  there too if the body is JSON), and whether `\uXXXX` escapes in the body are kept (sfn-local writes the characters themselves).
- Not measured for `Fail` and `States.JsonToString`: the message for having both `Error` and `ErrorPath` (or `Cause` and
  `CausePath`), a fixed `"Error": ""` (sfn-local returns `"error": ""`), spaces around the argument of the function (sfn-local
  allows them), and whether the real service accepts a filter there.
- Not measured: the request body when `Payload` of `lambda:invoke` is a string, for example from `States.JsonToString`. sfn-local
  sends it as a JSON string, with quotes.
- `ListExecutions` with any `mapRunArn` fails with `ResourceNotFound`, the real answer for a Map Run that does not exist; the shape of
  the ARN is not checked. The real list is eventually consistent, while sfn-local shows every change at once.
- Not measured for `ListExecutions`: whether the real service applies `statusFilter` before or after it cuts the page to `maxResults`
  (sfn-local filters first), the order of executions started in the same millisecond (sfn-local puts the one it accepted last first),
  the default page size (sfn-local uses the documented 100), a state machine ARN with an alias (sfn-local returns
  `StateMachineDoesNotExist`), and an ARN of another service, region or account (sfn-local checks only the prefix and the resource
  type).
- `StopExecution`:
  - for an ARN of another account, the real message names the caller. sfn-local does not know who calls, so it writes
    `arn:aws:iam::<SFN_LOCAL_ACCOUNT_ID>:root`, which is a placeholder and not a real caller;
  - an execution of an `EXPRESS` state machine can be stopped, because its ARN in sfn-local looks like a `STANDARD` one. On the real
    service it is another type of ARN and fails with `InvalidArn`;
  - not measured: stopping a `TIMED_OUT` execution (sfn-local returns its `stopDate`, as for the other ended ones), which error comes
    first when several parts of the ARN are wrong, an ARN that ends with an empty execution name, the order of messages when several
    arguments are wrong, and whether the length limits count characters outside ASCII as one.
- `GetExecutionHistory`:
  - the events of the children of a `DISTRIBUTED` Map are not kept anywhere, and the `mapRunArn` in `MapRunStarted` has the real shape
    but no operation accepts it;
  - `output` of `TaskSucceeded` has no `SdkHttpMetadata` or `SdkResponseMetadata`, and `input` and `output` are written without spaces,
    except the `input` of `ExecutionStarted`, which is the string that was given;
  - an execution of an `EXPRESS` state machine has a history, for the same reason as in `StopExecution`;
  - not measured: the default page size (sfn-local uses the documented 100), when `truncated` becomes `true` (always `false` in
    sfn-local), other fields of `TaskScheduled`, `"false"` as a string for a boolean, and the message for a value that is not a boolean;
  - not measured, for a Task: the events when `FunctionName` is not a string (sfn-local fails before `TaskScheduled`), when the function
    itself returns the error type `States.Runtime` (sfn-local writes `TaskFailed`) and when `ResultSelector` or `ResultPath` fails
    (`TaskSucceeded` stays);
  - not measured, for a Map: `previousEventId` when `MaxConcurrency` is above 1 but below the number of items (in sfn-local the next
    `MapIterationStarted` points to the last state event of the child that made room) or when the children end in another order than the
    items (`MapStateSucceeded` points to the last `MapIterationSucceeded`), the events of a Map that is retried (sfn-local starts
    again with `MapStateStarted` after `MapStateFailed`), and whether `MapIterationFailed` and `MapStateFailed` appear when an `INLINE`
    child fails with `States.Runtime` (they do in sfn-local).
- `Map` ([asl.md](asl.md#map)):
  - child executions and Map Runs are not visible through the API (no `ListMapRuns`, `DescribeMapRun` or `mapRunArn`);
  - in `DISTRIBUTED` mode without `MaxConcurrency` all the children start at once. If your local Lambda handles one request at a time, the time a call
    waits there counts toward the `TimeoutSeconds` of its Task. Each call also needs a connection of its own, so with thousands
    of items set `MaxConcurrency` or raise the open file limit;
  - when a child fails, the real service may still start another one before it stops (seen once with `MaxConcurrency: 1`);
    sfn-local starts none;
  - not measured: `Retry` on a Map state, a failing `ItemSelector` (sfn-local fails the execution with `States.Runtime` before any
    child starts), the cause for an unresolved `ItemsPath` deeper than `$.a`, `ItemsPath` into `$$`, the message for a state name used
    twice, whether the generated label in the child's ARN changes between executions (it does in sfn-local), and that ARN for a
    Map inside a Map.
  - the limit of 40 children at once in `INLINE` mode is from the AWS documentation, not measured. It does not say what a larger
    `MaxConcurrency` does; sfn-local keeps 40;
  - not measured in `INLINE` mode: what `Catch` receives when a child fails with only one of `Error` and `Cause` (sfn-local gives
    `null` for the missing one; with neither, `null` was measured with `Parallel`) or when a Task in a child times out (`"Cause": ""`,
    as for the `Catch` of the Task itself), and whether an outer Map catches the `States.ReferencePathConflict` of a Map inside it
    (sfn-local does not, as measured with an outer `Parallel`), and whether `States.TaskFailed` matches a `Fail` without `Error` (it does
    in sfn-local);
  - not measured: `ExecutionType` in `INLINE` mode and `Iterator` or `Parameters` in `DISTRIBUTED` mode (sfn-local rejects them), a mix of
    old and new names such as `ItemProcessor` with `Parameters` (sfn-local accepts it), and the message for both names of one field.
