# API

sfn-local speaks the Step Functions `awsJson1.0` protocol: every request is a `POST /` whose operation is named by the
`X-Amz-Target: AWSStepFunctions.<Operation>` header. SigV4 signatures are not verified; any credentials work.

## Operations

| Operation | Status |
|---|---|
| `CreateStateMachine` | supported (`name`, `definition`, `roleArn`, `type`) |
| `DescribeStateMachine` | supported |
| `ListStateMachines` | supported (no paging; everything in name order) |
| `StartExecution` | supported |
| `DescribeExecution` | supported |
| `UpdateStateMachine` | not implemented |
| `DeleteStateMachine` | not implemented |
| `StartSyncExecution` | not implemented |
| `StopExecution` | supported |
| `ListExecutions` | supported, except by `mapRunArn` |
| `GetExecutionHistory` | supported |

State machines and executions live in memory and are lost on restart.

The binary stops at once with exit status 0 on `SIGTERM` (`docker stop`) or `SIGINT` (Ctrl-C). It does not wait for running
executions; a Lambda invocation already sent is not stopped on the Lambda side.

### CreateStateMachine

- Creating the same name again with the same definition and role returns the existing state machine; a different
  definition or role fails with `StateMachineAlreadyExists`.
- A definition sfn-local cannot run fails with `InvalidDefinition` and a message starting with
  `UNSUPPORTED_BY_SFN_LOCAL:` (see [asl.md](asl.md)).
- The ARN is `arn:aws:states:<SFN_LOCAL_REGION>:<SFN_LOCAL_ACCOUNT_ID>:stateMachine:<name>`.

### StartExecution

Validation follows the order measured on the real service: ARN shape (`InvalidArn`), model constraints
(`ValidationException`: name up to 80 characters, input up to 262144 bytes), state machine existence
(`StateMachineDoesNotExist`), name characters (`InvalidName`) and input JSON (`InvalidExecutionInput`), and finally an
existing execution with the same name. Starting again with the same name and byte-identical input while the first
execution is `RUNNING` returns the first execution; otherwise it fails with `ExecutionAlreadyExists`.

A missing `name` gets a UUID; a missing `input` becomes `{}`.

The execution ARN replaces `:stateMachine:` with `:execution:` and appends the name.

### DescribeExecution

Keys are omitted rather than set to `null`: `stopDate` only after the execution ends, `output` only for `SUCCEEDED`,
`error` and `cause` only for `FAILED` and `ABORTED`. `TIMED_OUT` has neither `error` nor `cause`.

### StopExecution

Stops a running execution and returns `{"stopDate": ...}`. The execution becomes `ABORTED`; `DescribeExecution` shows the same
`stopDate` and the `error` and `cause` that were given (a missing or `null` one has no key, an empty string stays empty).

- When the response arrives, nothing of the execution is running any more: waits of `Wait` and `Retry` end, the children of a `Map`
  stop, and no new Lambda invocation starts. An invocation already sent is dropped without reading its response, but it is not
  stopped on the Lambda side.
- Stopping an execution that has already ended is not an error. It returns the original `stopDate` and changes nothing.
- The name stays taken: starting an execution with the same name fails with `ExecutionAlreadyExists`, even with the same input.
- `error` can have up to 256 characters and `cause` up to 32768.

Validation follows the order measured on the real service: the arguments (`ValidationException`), the ARN shape (`InvalidArn`, or
`AccessDeniedException` for another account), and the execution (`ExecutionDoesNotExist`).

### ListExecutions

Returns the executions of `stateMachineArn`, the most recently started first. Each item has `executionArn`,
`stateMachineArn`, `name`, `status`, `redriveCount` (always `0`), `startDate` and, once the execution has ended, `stopDate`.

- `statusFilter`: `RUNNING`, `SUCCEEDED`, `FAILED`, `TIMED_OUT` or `ABORTED`. `PENDING_REDRIVE` and any `redriveFilter` fail with
  `ValidationException`, as they do on the real service together with `stateMachineArn`.
- `maxResults`: 0 to 1000. Without it, or with `0`, a page has up to 100 executions. The filter is applied before the page is cut.
- `nextToken` is present only when there is more. Executions that start between two pages do not shift the next page. As on the real
  service, `maxResults`, `statusFilter` and even `stateMachineArn` may change between pages.
- `mapRunArn` always fails with `ResourceNotFound`, because Map Runs are not visible through the API. Giving both ARNs or
  neither fails with `ValidationException`.
- An `EXPRESS` state machine fails with `StateMachineTypeNotSupported`. A state machine ARN with a version (`...:1`) gives an empty
  list if the state machine exists.

Validation follows the order measured on the real service: the arguments (`ValidationException`), the ARN shape (`InvalidArn`), the
state machine (`StateMachineDoesNotExist`), and `nextToken` (`InvalidToken`).

### GetExecutionHistory

Returns the events of an execution, the oldest first. A running execution gives the events so far. The event types, their order, `id`,
`previousEventId` and the details follow what was measured on the real service.

| Part of the execution | Events |
|---|---|
| Start and end | `ExecutionStarted`, then `ExecutionSucceeded`, `ExecutionFailed`, `ExecutionTimedOut` or `ExecutionAborted` |
| Every state | `<Type>StateEntered` and `<Type>StateExited`. A state that fails the execution has no `Exited` event; one that moves on through `Catch` has |
| Task with `lambda:invoke` | `TaskScheduled`, `TaskStarted`, then `TaskSucceeded`, `TaskFailed` or `TaskTimedOut`, once for every attempt |
| Task with a function ARN | the same with `LambdaFunction` instead of `Task` (`LambdaFunctionScheduled`, ...) |
| Map | `MapStateStarted`, then `MapStateSucceeded` or `MapStateFailed` |
| Map, `INLINE` | also `MapIterationStarted`, then `MapIterationSucceeded` or `MapIterationFailed`, and the events of the states in each child |
| Map, `DISTRIBUTED` | also `MapRunStarted`, then `MapRunSucceeded` or `MapRunFailed`. The children are other executions, so their events are not here |

- `reverseOrder: true` returns the newest first. `id` and `previousEventId` stay the same.
- `maxResults`: 0 to 1000. Without it, or with `0`, a page has up to 100 events.
- `nextToken` is present only when there is more. `maxResults` and `includeExecutionData` may change between pages; another
  `reverseOrder` or another execution fails with `InvalidToken`.
- `includeExecutionData: false` removes `input`, `output`, `inputDetails` and `outputDetails`. The `parameters` of `TaskScheduled` and
  the `error` and `cause` of failures stay.

Validation follows the order measured on the real service: the arguments (`ValidationException`), the ARN shape (`InvalidArn`, or
`AccessDeniedException` for another account), the execution (`ExecutionDoesNotExist`), and `nextToken` (`InvalidToken`).

## Errors

Errors are HTTP 400 with `{"__type": "<namespace>#<name>", "message": "..."}`. Service errors use the
`com.amazonaws.swf.service.v2.model` namespace and `ValidationException` uses `com.amazon.coral.validate`, as the real
service does. A body that is not a JSON object, or a field of the wrong type, returns `{"__type": "SerializationException"}`.
`ListExecutions`, `StopExecution` and `GetExecutionHistory` return the measured form for a field of the wrong type instead:
`{"__type": "com.amazon.coral.service#SerializationException", "Message": "..."}`, with a capital `M`. For a boolean, an array or an
object there is no `Message`, because the real text is not measured. `AccessDeniedException` has the same namespace and the capital
`M` too.

A not-implemented operation returns `{"__type": "NotImplemented", "message": "sfn-local: <Operation> is not implemented yet"}`.
`NotImplemented` is specific to sfn-local; it is a 4xx so that SDKs do not retry.

A missing header, a missing `AWSStepFunctions.` prefix, or an unknown operation name returns
`{"__type": "UnknownOperationException"}`.
