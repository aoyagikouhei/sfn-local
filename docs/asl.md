# ASL support

sfn-local interprets Amazon States Language definitions itself. Anything it cannot run is rejected when the definition
is loaded (at startup or by `CreateStateMachine`) with a message starting with `UNSUPPORTED_BY_SFN_LOCAL:`, instead of
failing halfway through an execution.

## Supported

| Feature | Notes |
|---|---|
| States | `Task`, `Choice`, `Wait`, `Map` (see [Map](#map)), `Pass`, `Succeed`, `Fail` |
| Paths | `InputPath`, `OutputPath`, `ResultPath`, including `null` |
| Templates | `Parameters`, `ResultSelector`, `ItemSelector` with `.$` fields |
| JSONPath | reference paths only: `$`, `$.a.b`, `$['a b']`, `$.a[0]`, and the context object `$$`. Several names in one bracket (`$['a','b']`) are rejected |
| JSONPath filter | `$.results[?(@.status=='failed')]`, only in `Parameters`, `ResultSelector` and `ItemSelector`. See [Filters](#filters). |
| Intrinsic functions | `States.JsonToString(<path>)` only, in templates, `ErrorPath` and `CausePath`. See [States.JsonToString](#statesjsontostring). |
| Context object | `$$.Execution.{Id,Input,Name,RoleArn,StartTime}`, `$$.StateMachine.{Id,Name}`, `$$.State.{Name,EnteredTime,RetryCount}`, and `$$.Map.Item.{Index,Value,Source}` in `ItemSelector` (`Source` in `DISTRIBUTED` mode only) |
| Errors | `Retry` (`IntervalSeconds`, `MaxAttempts`, `BackoffRate`, `MaxDelaySeconds`), `Catch` (`ResultPath`), `States.ALL`, `States.TaskFailed` |
| Timeouts | top-level `TimeoutSeconds` (the execution becomes `TIMED_OUT`), Task `TimeoutSeconds` (`States.Timeout`) |

### Choice

`Choices` are evaluated in order and the first match wins; `Default` is used when nothing matches. `Variable` is read
after `InputPath` and may use the context object. `OutputPath` is applied before the next state.

| Comparison | Matches when |
|---|---|
| `StringEquals` | the value is that string. A value that is not a string does not match. |
| `IsPresent` | the path resolves (`true`) or does not resolve (`false`). `null` is present; `$.failed[0]` of an empty array is not. |

If nothing matches and there is no `Default`, the execution fails with `States.Runtime` (not `States.NoChoiceMatched`), as
on the real service. If the `Variable` of a `StringEquals` does not resolve, it fails with `States.Runtime` even when there
is a `Default`.

Every other comparison, `And` / `Or` / `Not`, and the `...Path` comparisons are rejected when the definition is loaded.
So is any field a Choice state cannot have, such as `Next`, `Retry` or `ResultPath`, or an unknown one
(`Field 'Unknown' is not supported`).

### Wait

A Wait state really waits, then passes its input on. To make the waits shorter, see
[Wait time scale](configuration.md#wait-time-scale). It must have exactly one of these fields:

| Field | Value |
|---|---|
| `Seconds` | an integer from 0 to 99999999. Anything else is rejected when the definition is loaded. |
| `SecondsPath` | a reference path, read after `InputPath`, to a non-negative integer or a string holding one (`"1"`). There is no upper limit of 99999999 here. |

If the `SecondsPath` value is missing, negative or not an integer (`1.0` is not one), the execution fails with
`States.Runtime`. The top-level `TimeoutSeconds` still applies while waiting.

`Timestamp`, `TimestampPath`, and a `SecondsPath` into the context object (`$$`) are rejected when the definition is loaded.
So are the fields a Wait state cannot have (`Parameters`, `ResultSelector`, `Result`, `ResultPath`, `Retry`, `Catch`).

### Map

A Map state runs its `ItemProcessor` once per item. `ProcessorConfig` selects one of two modes:

| | `INLINE` | `DISTRIBUTED` |
|---|---|---|
| `ProcessorConfig` | omitted, `{}` or `{"Mode": "INLINE"}` | `{"Mode": "DISTRIBUTED", "ExecutionType": "STANDARD"}` |
| Items | an array | an array, or an object, which becomes an array of `{"Key", "Value"}` |
| Children at once | 40 at most, also when `MaxConcurrency` is `0`, omitted or larger | `MaxConcurrency`; `0` or omitted means no limit (10,000 on the real service) |
| `$$` inside a child | `$$.Execution` and `$$.StateMachine` of the parent | `$$.Execution` and `$$.StateMachine.Id` of the child, which is an execution of its own |
| A child fails | the Map state fails with the `Error` and `Cause` of the child | the Map state fails with `States.ExceedToleratedFailureThreshold` |
| `States.Runtime` in a child | fails the execution; `Retry` and `Catch` of the Map state do not match it | as any other failure of a child |

| Field | Notes |
|---|---|
| `ItemsPath` | a reference path to the items, read after `InputPath`; `$` if omitted. |
| `ItemSelector` | a template for the input of each child, which is the item itself if omitted. `$` is the input of the Map state, and `$$` has the parent execution and `$$.Map.Item.{Index,Value}` (and `Source` in `DISTRIBUTED` mode). |
| `MaxConcurrency` | how many children run at once, within the limit of the mode. |
| `ResultSelector`, `ResultPath`, `OutputPath` | applied to the array of child outputs, which is in the order of the items. |
| `Retry`, `Catch` | as in a Task state. A retry runs all the children again. |

- If a child fails, the other children stop at once.
- `$$.State` inside a child is the state of the child, and there is no `$$.Map`.
- In `DISTRIBUTED` mode a child is not visible through the API: `DescribeExecution` does not find it. As on the real service, its
  error is not in the result of the Map state. It is only in the [execution log](configuration.md#execution-log), as `MapChildFailed`
  (when embedding sfn-local, set `log`). The history of a child is not kept, so a `States.Runtime` there
  names the state without an event id.
- If `ItemsPath` does not resolve, the execution fails with `States.ReferencePathConflict`. If its value is not of a type in the table
  above, it fails with `States.Runtime`. `Catch` does not match either of them.
- If a child in `INLINE` mode ends with a `Fail` state that has no `Error` and no `Cause`, `Catch` receives `{"Error": null, "Cause": null}`.
- The older names `Iterator` (for `ItemProcessor`) and `Parameters` (for `ItemSelector`) work in `INLINE` mode. A definition with both
  the old and the new name of a field is rejected.
- The top-level `TimeoutSeconds` stops the children too.
- State names must be unique in the whole definition, including inside `ItemProcessor` or `Iterator`.

These are rejected when the definition is loaded: `EXPRESS` children, `ExecutionType` in `INLINE` mode, `ItemReader`,
`ItemBatcher`, `ResultWriter`, `Label`, `MaxConcurrencyPath`, `ToleratedFailureCount` and `ToleratedFailurePercentage` (and their
`...Path` forms), `Iterator` and `Parameters` in `DISTRIBUTED` mode, and any unknown field.

### Fail

`Error` and `Cause` are fixed strings. `ErrorPath` and `CausePath` read them from the input of the state instead, with a
reference path (which may use `$$`) or `States.JsonToString`, for example `"CausePath": "States.JsonToString($.failed)"`.

- `Error` with `ErrorPath`, or `Cause` with `CausePath`, is rejected when the definition is loaded.
- If the path does not resolve or its value is not a string, the execution fails with `States.Runtime`. If both paths are
  wrong, the cause is about `ErrorPath`.
- An empty string from `CausePath` gives `"cause": ""`; from `ErrorPath`, `DescribeExecution` has no `error`.

### States.JsonToString

`States.JsonToString($.a)` gives the value as JSON text: no spaces, keys in input order, and only `"`, `\` and control
characters escaped. A string keeps its quotes. If the path does not resolve, the execution fails with `States.Runtime`.

The argument must be one reference path. Filters, literals, several arguments, nested functions and every other intrinsic
function are rejected when the definition is loaded.

### Filters

A template field can select array elements with `[?(@.field=='value')]` at the end of a path, for example
`"failed.$": "$.results[?(@.status=='failed')]"`. The result is an array of the matching elements in their original order.

- The left side is a field name after `@`, which may be nested (`@.Payload.status`, `@['a b']`). The right side is a string
  in single quotes without `\`. Spaces are allowed around `==` and just inside the parentheses.
- An element that does not have the field does not match.
- If nothing matches the result is `[]`, and a single match is still an array.
- If the path before the filter does not resolve because something is missing, the result is `[]`. If it breaks at a value
  that cannot be followed (`$.a.b[?(...)]` when `a` is `null` or a string), the execution fails with `States.Runtime`.
- If its value is an object, the object itself is tested as a single element.
- If its value is anything else (`null`, a string, a number, a boolean), the execution fails with `States.Runtime`.
- If the field of any element is a number, the execution fails with `States.Runtime`
  (`Invalid comparison between different data types`), even when other elements match. `null`, a boolean, an object or an
  array just does not match.

These follow measurements of the real service (2026-12-22). The shapes that were not measured are in
[caveats.md](caveats.md).

Every other filter (other operators, `&&` / `||`, numbers, wildcards, `..`, a path after the filter) is rejected when the
definition is loaded. So are filters in `InputPath` and `OutputPath`, which the real service accepts. `Variable` and
`ResultPath` take reference paths, which cannot have a filter.

### Path errors

A path that does not resolve at runtime fails the execution with `States.Runtime`, which `Retry` and `Catch` do not match.

As on the real service, the `cause` of a `States.Runtime` starts with the name of the state and the `id` of its `...StateEntered`
event in the [history](api.md#getexecutionhistory):

```
An error occurred while executing the state 'A' (entered at the event id #2). Invalid path '$.a' : No results for path: $['a']
```

For a child of an `INLINE` Map they are those of the state inside the child. An `ItemsPath` that points to a value of the wrong type
gives a `cause` without this prefix, and so does a `Fail` state or a Lambda function that uses the error name `States.Runtime`.

One exception: in `Parameters`, `ResultSelector` and `ItemSelector`, a path ending with an index past the end of an array (`$.a[0]` when `a`
is `[]`) gives `null`. If `a` is not an array, it is still an error.

### Key order

Object keys keep the order of the input and the definition, in outputs and in what is sent to Lambda.

## Not supported yet

`Parallel` states; `Map` states with [the fields above](#map); `Timestamp` / `TimestampPath` in `Wait`; `Choice` comparisons other than `StringEquals` and `IsPresent`; intrinsic functions other than [`States.JsonToString`](#statesjsontostring); JSONata;
`Assign`; JSONPath wildcards, functions (`length()`), `..` and filters other than [the one above](#filters); `HeartbeatSeconds` is ignored;
`JitterStrategy` is ignored.

## Task resources and Lambda

| `Resource` | Result |
|---|---|
| `arn:aws:states:::lambda:invoke` | `{"ExecutedVersion", "Payload", "StatusCode"}`. `Parameters` must contain `FunctionName`; `Payload` is sent as the request body and `InvocationType` as `X-Amz-Invocation-Type`. |
| `arn:aws:lambda:<region>:<account>:function:<name>[:<qualifier>]` | the function's return value; the effective input is sent as the request body. |

Other resources (other service integrations, `.sync`, `.waitForTaskToken`, activities) are rejected.

Functions are invoked with `POST <SFN_LOCAL_LAMBDA_ENDPOINT>/2015-03-31/functions/<name>/invocations`, without signing.
The function name is taken from a plain name, a full ARN or a partial ARN; a version or alias becomes `?Qualifier=`.
If your local Lambda runtime registers the function under another name, map it with
[`SFN_LOCAL_LAMBDA_FUNCTION_MAP`](configuration.md#lambda-function-names).

| Lambda response | Task result |
|---|---|
| 2xx without `X-Amz-Function-Error` | success. The body is not inspected, so `{"error": ...}` is still a success. |
| 2xx with `X-Amz-Function-Error` | error `errorType` from the body, cause = the body (for `lambda:invoke`, JSON rewritten without spaces) |
| non-2xx whose body has `errorType` | same as above (`cargo lambda watch` reports function errors as HTTP 500) |
| other non-2xx | `Lambda.<x-amzn-ErrorType>` if the header is present, otherwise `Lambda.ServiceException` |
| connection failure, or no endpoint configured | `Lambda.SdkClientException` |

sfn-local does not add retries of its own: if your definition has the `Retry` that the CDK `LambdaInvoke` construct adds by
default, a Lambda that is not up yet is retried with that backoff.
