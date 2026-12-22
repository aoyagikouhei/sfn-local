# 実測: GetExecutionHistory・ListExecutions・StopExecution と、フィルタ・Wait の残り（2026-12-22）

本物の Step Functions（JSONPath）で測った結果（#30）。同じ日の [1 回目の実測](measurements-2026-12-22.md)（#2）の続き。

- 読み方: [GetExecutionHistory](#getexecutionhistory)（#13）、[ListExecutions](#listexecutions)（#14）、[StopExecution](#stopexecution)（#15）は、
  [共通の決まり](#共通の決まり)と合わせて、その節だけで読める。
- 測り方: [`tools/measure/issue-30.py`](../../tools/measure/issue-30.py)。文中の `sdk-ok` などは、スクリプトの定義の名前。
- 件数: 87 件、未測定 0 件。1 つのアカウントで 1 回だけ流した結果。
- これは本物の記録で、sfn-local の今の挙動ではない。今の挙動は [api.md](../api.md)・[asl.md](../asl.md)・[caveats.md](../caveats.md) にある。

## 共通の決まり

`GetExecutionHistory`・`ListExecutions`・`StopExecution` で同じだったこと。

### 検証の順

1. 引数の形（モデル制約。`ValidationException`）
2. ARN の形（`InvalidArn`）
3. 実行・ステートマシンがあるか（`ExecutionDoesNotExist`・`StateMachineDoesNotExist`）
4. `nextToken` の中身（`InvalidToken`）

2 つを同時に誤った要求で確かめた。`StopExecution` は 1 が先に来ることだけを確かめた。JSON の型の誤り（`SerializationException`）を、ほかの誤りと組み合わせては測っていない。

### エラーの本文

どれも HTTP 400。

| `__type` | メッセージのキー |
|---|---|
| `com.amazon.coral.validate#ValidationException` | `message` |
| `com.amazonaws.swf.service.v2.model#<InvalidArn など>` | `message` |
| `com.amazon.coral.service#SerializationException` | **`Message`**（大文字） |
| `com.amazon.coral.service#AccessDeniedException` | **`Message`**（大文字） |

モデル制約の文言は `1 validation error detected: <誤り>`。2 つあれば `2 validation errors detected: <誤り>; <誤り>`。

| 誤り | 文言（`<誤り>` の部分） |
|---|---|
| 必須の `executionArn` が無い | `Value null at 'executionArn' failed to satisfy constraint: Member must not be null` |
| ARN が空文字列 | `Value '' at 'executionArn' failed to satisfy constraint: Member must have length greater than or equal to 1` |
| ARN が 257 文字以上 | `Value '<ARN>' at 'executionArn' failed to satisfy constraint: Member must have length less than or equal to 256` |
| `maxResults: -1` | `Value '-1' at 'maxResults' failed to satisfy constraint: Member must have value greater than or equal to 0` |
| `maxResults: 1001` | `Value '1001' at 'maxResults' failed to satisfy constraint: Member must have value less than or equal to 1000` |
| `nextToken: ""` | `Value '' at 'nextToken' failed to satisfy constraint: Member must have length greater than or equal to 1` |

JSON の型の誤り。

| 送った値 | 結果 |
|---|---|
| 整数の項目に `"1"` | `SerializationException` / `STRING_VALUE can not be converted to an Integer` |
| 文字列の項目に `1` | `SerializationException` / `NUMBER_VALUE can not be converted to a String` |
| 整数の項目に `1.5` | 受け付ける（`1` として扱った） |
| 真偽値の項目に `"true"` | 受け付ける（`true` として扱った） |

後ろの 2 つは `GetExecutionHistory` だけで測った。

### 実行の ARN の形

`GetExecutionHistory` と `StopExecution` で同じ。

| ARN | 結果 |
|---|---|
| 無い実行、無いステートマシンの実行 | `ExecutionDoesNotExist` / `Execution Does Not Exist: '<ARN>'` |
| 実行名に使えない文字（`*`）がある | 同じ `ExecutionDoesNotExist` |
| `abc` | `InvalidArn` / `Invalid Arn: 'Invalid ARN prefix: abc'` |
| ステートマシンの ARN | `InvalidArn` / `Invalid Arn: 'Resource type not valid in this context: stateMachine'` |
| EXPRESS の実行の ARN | `InvalidArn` / `Invalid Arn: 'Resource type not valid in this context: express'` |
| 実行名の部分が無い（`…:execution:<ステートマシン名>`） | `InvalidArn` / `Invalid Arn: 'Resource path not valid: <ARN>'` |
| サービスが `lambda` | `InvalidArn` / `Invalid Arn: 'Service not valid in this context: lambda'` |
| 別のリージョン | `InvalidArn` / `Invalid Arn: 'Expected the ARN <ARN> to be within region (<自分のリージョン>).'` |
| 別のアカウント | `AccessDeniedException` / `User: <呼び出した人の ARN> is not authorized to access this resource` |

## GetExecutionHistory

### 応答

`events` と、続きがあるときだけ `nextToken`。イベント 1 つの形。

```json
{
  "__type": "com.amazonaws.swf.base.model#HistoryEvent",
  "id": 2,
  "previousEventId": 0,
  "timestamp": 1797941787.654,
  "type": "WaitStateEntered",
  "stateEnteredEventDetails": {"input": "{}", "inputDetails": {"truncated": false}, "name": "A"}
}
```

- `id` は 1 からの連番。`timestamp` は epoch 秒の小数（ミリ秒まで）。
- `__type` は全イベントに付く（SDK は読まない項目）。
- `input`・`output` のあるところには `inputDetails`・`outputDetails`（`{"truncated": false}`）が付く。例外は `taskScheduledEventDetails` の
  `parameters` で、付かない。
- 走っている実行も読める。そこまでのイベントが返る。

### 引数

| 引数 | 結果 |
|---|---|
| `reverseOrder: true` | 新しいものから。`id` と `previousEventId` の値は変わらない |
| `maxResults: 0` | 指定しないのと同じ（10 件が全部返った） |
| `maxResults` がちょうど件数 | 全部返り、`nextToken` は無い |
| `nextToken` | 続きから。`maxResults` を変えても、省いても、`includeExecutionData` を変えてもよい |
| `nextToken` を、向き（`reverseOrder`）を変えて・別の実行で使う | `InvalidToken` / `Invalid Token` |
| `nextToken: "abc"` | `InvalidToken` / `Invalid Token` |
| `includeExecutionData: false` | 下のとおり |

`includeExecutionData: false` では、`input`・`output` と `inputDetails`・`outputDetails` がキーごと無くなる。`<…>EventDetails` 自体は残る
（`"executionSucceededEventDetails": {}`）。**`taskScheduledEventDetails.parameters` と、失敗の `error`・`cause` は残る。**

### 詳細のフィールド

| `type` | 詳細のキー | 中身（`…Details` は略） |
|---|---|---|
| `ExecutionStarted` | `executionStartedEventDetails` | `input`、`roleArn` |
| `ExecutionSucceeded` | `executionSucceededEventDetails` | `output` |
| `ExecutionFailed` | `executionFailedEventDetails` | `error`、`cause`（無いものはキーごと無い。両方無ければ `{}`） |
| `ExecutionTimedOut` | `executionTimedOutEventDetails` | `error`（`"States.Timeout"`）。`cause` は無い |
| `ExecutionAborted` | `executionAbortedEventDetails` | 渡した `error`・`cause`。渡さなければ `{}` |
| `<種類>StateEntered` | `stateEnteredEventDetails` | `name`、`input` |
| `<種類>StateExited` | `stateExitedEventDetails` | `name`、`output` |
| `TaskScheduled` | `taskScheduledEventDetails` | `resourceType`（`"lambda"`）、`resource`（`"invoke"`）、`region`、`parameters`、`TimeoutSeconds` があれば `timeoutInSeconds` |
| `TaskStarted` | `taskStartedEventDetails` | `resourceType`、`resource` |
| `TaskSucceeded` | `taskSucceededEventDetails` | `resourceType`、`resource`、`output` |
| `TaskFailed` | `taskFailedEventDetails` | `resourceType`、`resource`、`error`、`cause` |
| `TaskTimedOut` | `taskTimedOutEventDetails` | `resourceType`、`resource`、`error`（`"States.Timeout"`）。`cause` は無い |
| `LambdaFunctionScheduled` | `lambdaFunctionScheduledEventDetails` | `resource`（関数の ARN）、`input`、`TimeoutSeconds` があれば `timeoutInSeconds` |
| `LambdaFunctionStarted` | 無し | |
| `LambdaFunctionSucceeded` | `lambdaFunctionSucceededEventDetails` | `output` |
| `LambdaFunctionFailed` | `lambdaFunctionFailedEventDetails` | `error`、`cause` |
| `LambdaFunctionTimedOut` | `lambdaFunctionTimedOutEventDetails` | `error`（`"States.Timeout"`）。`cause` は無い |
| `MapStateStarted` | `mapStateStartedEventDetails` | `length` |
| `MapIterationStarted`・`MapIterationSucceeded`・`MapIterationFailed` | `mapIteration…EventDetails` | `name`（Map ステートの名前）、`index`（0 から） |
| `MapRunStarted` | `mapRunStartedEventDetails` | `mapRunArn` |
| `MapRunFailed` | `mapRunFailedEventDetails` | `error`、`cause` |
| `MapRunSucceeded`・`MapStateSucceeded`・`MapStateFailed` | 無し | |

`stateEnteredEventDetails.input` は `Parameters` を掛ける前の、ステートに届いた入力（`InputPath` が解決する形では測っていない）。`TaskScheduled` の `parameters` は
`{"FunctionName":…,"Payload":…}` を空白の無い JSON にしたもの、`LambdaFunctionScheduled` の `input` は `Parameters` を解いた後の値。

### イベントの並び

`id ← previousEventId` で書く。

**`previousEventId` の決まり**
- 最初のステートの `…StateEntered` は `0`（`1` ではない）。
- `ExecutionTimedOut` と `ExecutionAborted` はいつも `0`。
- 1 本道のところは、直前のイベントの `id`。
- Map のところは飛ぶことがある。下の表の値のまま。

**Pass・Choice・Wait・Succeed**（`basic/wait`）

```
1←0 ExecutionStarted      2←0 PassStateEntered    3←2 PassStateExited
4←3 ChoiceStateEntered    5←4 ChoiceStateExited   6←5 WaitStateEntered   7←6 WaitStateExited
8←7 SucceedStateEntered   9←8 SucceedStateExited  10←9 ExecutionSucceeded
```

**失敗**

| 場面 | 並び |
|---|---|
| Fail ステート | `1←0 ExecutionStarted`、`2←0 FailStateEntered`、`3←2 ExecutionFailed`（`FailStateExited` は無い） |
| ステートの中の `States.Runtime`（パスが解決しない、Choice の不一致など） | `…StateEntered` のすぐ後に `ExecutionFailed` |
| Task の `Parameters` が解決しない | 同じ（`TaskScheduled` は出ない）。`cause` には前置きが付く |
| 実行の時間切れ、Wait の途中 | `2←0 WaitStateEntered`、`3←0 ExecutionTimedOut` |
| 実行の時間切れ、Task の途中 | `…`、`4←3 TaskStarted`、`5←0 ExecutionTimedOut` |

`cause` の前置き `(entered at the event id #<n>)` の `n` は、そのステートの `…StateEntered` の `id` と一致した（2 つ目のステートなら `#4`）。

**Task**（`lambda:invoke`）。関数の ARN を直に書いた Task は、`Task…` を `LambdaFunction…` に読み替えれば同じ並び
（`TaskStateEntered`・`TaskStateExited` はそのまま）。

| 場面 | 並び |
|---|---|
| 成功 | `2←0 TaskStateEntered`、`3←2 TaskScheduled`、`4←3 TaskStarted`、`5←4 TaskSucceeded`、`6←5 TaskStateExited`、`7←6 ExecutionSucceeded` |
| 失敗、無い関数 | `…`、`5←4 TaskFailed`、`6←5 ExecutionFailed` |
| 時間切れ | `…`、`5←4 TaskTimedOut`、`6←5 ExecutionFailed`（`error` は `States.Timeout`） |
| Retry で成功 | `…`、`5←4 TaskFailed`、`6←5 TaskScheduled`、`7←6 TaskStarted`、`8←7 TaskSucceeded`、`9←8 TaskStateExited`、`10←9 ExecutionSucceeded` |
| Retry を使い切る | `…`、`8←7 TaskFailed`、`9←8 ExecutionFailed` |
| Catch | `…`、`5←4 TaskFailed`（か `TaskTimedOut`）、`6←5 TaskStateExited`、`7←6 PassStateEntered`、`…` |

- Retry の待ちはイベントにならない。やり直しの `TaskScheduled` は、待った後の時刻で出る。
- Catch で移るときの `TaskStateExited` の `output` は、`ResultPath` でエラーを入れた後の値。

**Inline の Map**

`MaxConcurrency: 1`、要素 2 つ（`inline-ok/two`）。

```
2←0 MapStateEntered          3←2 MapStateStarted
4←3 MapIterationStarted 0    5←4 PassStateEntered   6←5 PassStateExited    7←6 MapIterationSucceeded 0
8←6 MapIterationStarted 1    9←8 PassStateEntered   10←9 PassStateExited   11←10 MapIterationSucceeded 1
12←11 MapStateSucceeded      13←11 MapStateExited   14←13 ExecutionSucceeded
```

`MaxConcurrency` 無し、要素 3 つ（`inline-parallel`）。先に全部の `MapIterationStarted` が並び、後は要素の順に終わりまで進んだ。

```
4←3 MapIterationStarted 0    5←3 MapIterationStarted 1    6←3 MapIterationStarted 2
7←4 PassStateEntered         8←7 PassStateExited          9←8 MapIterationSucceeded 0
10←5 PassStateEntered        11←10 PassStateExited        12←11 MapIterationSucceeded 1
13←6 PassStateEntered        14←13 PassStateExited        15←14 MapIterationSucceeded 2
16←15 MapStateSucceeded      17←15 MapStateExited         18←17 ExecutionSucceeded
```

子の中で待ちがあれば混ざる（要素ごとに Wait があると、`WaitStateEntered` が続けて並んだ）。

| 場面 | 並び |
|---|---|
| 空の配列 | `3←2 MapStateStarted`（`length` 0）、`4←3 MapStateSucceeded`、`5←3 MapStateExited`、`6←5 ExecutionSucceeded` |
| 子が失敗（2 つ目の要素） | `13←12 FailStateEntered`、`14←13 MapIterationFailed`、`15←13 MapStateFailed`、`16←15 ExecutionFailed` |
| 子の失敗を Map の Catch で拾う | `7←6 FailStateEntered`、`8←7 MapIterationFailed`、`9←7 MapStateFailed`、`10←9 MapStateExited`、`11←10 PassStateEntered`、`…` |
| `ItemsPath` が無い・配列でない | `2←0 MapStateEntered`、`3←2 ExecutionFailed`（`MapStateStarted` も `MapStateFailed` も無い） |

`ItemsPath` の先が無いときの `States.ReferencePathConflict` は、**Map 自身の `Catch` の `States.ALL` でも拾えなかった**（Inline・Distributed とも）。

**Distributed の Map の親**。子のイベントは親の履歴に出ない（子の実行の履歴にある）。

| 場面 | 並び |
|---|---|
| 成功 | `3←2 MapStateStarted`、`4←3 MapRunStarted`、`5←4 MapRunSucceeded`、`6←5 MapStateSucceeded`、`7←4 MapStateExited`、`8←7 ExecutionSucceeded` |
| 空の配列 | 成功と同じ（`length` 0。Map Run もできる） |
| しきい値を超えて失敗 | `4←3 MapRunStarted`、`5←4 MapRunFailed`、`6←5 MapStateFailed`、`7←6 ExecutionFailed` |
| 失敗を Map の Catch で拾う | `…`、`6←5 MapStateFailed`、`7←6 MapStateExited`、`8←7 PassStateEntered`、`…` |

子の実行の履歴は、ふつうの実行と同じ形（`1←0 ExecutionStarted` から始まる）。

### 測っていないこと

Parallel の並び、1,000 件を超える履歴、`maxResults` を省いたときの既定の件数、`truncated: true` になる大きさ、`TaskScheduled` に出るほかのフィールド。

## ListExecutions

### 応答

`executions` と、続きがあるときだけ `nextToken`。1 件の形（走っているものには `stopDate` が無い。`redriveCount` はどれも `0`）。

```json
{"executionArn": "…", "stateMachineArn": "…", "name": "e4", "status": "SUCCEEDED", "redriveCount": 0,
 "startDate": 1797941790.217, "stopDate": 1797941790.274}
```

**並びは、新しく始まったものから。** 名前の順でも、終わった順でもない（`e3`・`e1`・`e5`・`e2`・`e4` の順に始めて、`e4`・`e2`・`e5`・`e1`・`e3` が返った）。
同じミリ秒に始まったものの順は測っていない。

Distributed の子の実行は、`mapRunArn` で引くと出る（1 件の形は記録していない）。親のステートマシンで引いたときに混ざるかは測っていない。

### 引数

| 引数 | 結果 |
|---|---|
| `statusFilter` | `RUNNING`・`SUCCEEDED`・`FAILED`・`TIMED_OUT`・`ABORTED`。合うものが無ければ `[]` |
| `maxResults: 0` | 指定しないのと同じ（5 件が全部返った） |
| `maxResults` がちょうど件数 | 全部返り、`nextToken` は無い |
| `maxResults: 1` と `statusFilter: SUCCEEDED` | 新しい方の `SUCCEEDED` 1 件と `nextToken`。その 1 件は全体の先頭でもあったので、絞ってから切るのか、切ってから絞るのかは決められない |
| `nextToken` | 続きから。`maxResults` を変えてもよい |
| `nextToken` を、別の `statusFilter` で使う | エラーにならず、続きの位置から後ろを新しい `statusFilter` で絞る |
| `nextToken` を、別のステートマシンで使う | エラーにならない（一度も流していないステートマシンで `[]`） |

一度も流していないステートマシンは `[]`。AWS の文書では本物の一覧は結果整合だが、遅れは今回は記録していない。

### エラー

| 要求 | 結果 |
|---|---|
| `statusFilter` が知らない値・空文字列・小文字（`running`） | `ValidationException` / `1 validation error detected: Value 'BAD' at 'statusFilter' failed to satisfy constraint: Member must satisfy enum value set: [SUCCEEDED, TIMED_OUT, PENDING_REDRIVE, ABORTED, FAILED, RUNNING]` |
| `statusFilter: PENDING_REDRIVE` | `ValidationException` / `StatusFilter of PENDING_REDRIVE cannot be applied to ListExecutions call with StateMachine ARN` |
| `redriveFilter` を `stateMachineArn` と | `ValidationException` / `RedriveFilter cannot be applied to ListExecutions call with StateMachine ARN` |
| `stateMachineArn` も `mapRunArn` も無い、両方ある | `ValidationException` / `Must provide a StateMachine ARN or MapRun ARN` |
| `stateMachineArn: ""` | `ValidationException` / `1 validation error detected: Value '' at 'stateMachineArn' failed to satisfy constraint: Member must have length greater than or equal to 1` |
| `nextToken: "abc"` | `InvalidToken` / **`Invalid Token: 'Invalid token'`**（`GetExecutionHistory` と文言が違う） |
| 無いステートマシン | `StateMachineDoesNotExist` / `State Machine Does Not Exist: '<ARN>'` |
| 実行の ARN | `InvalidArn` / `Invalid Arn: 'Resource type not valid in this context: execution'` |
| `abc` | `InvalidArn` / `Invalid Arn: 'Invalid ARN prefix: abc'` |
| EXPRESS のステートマシン | `StateMachineTypeNotSupported` / `This operation is not supported by this type of state machine` |
| 無い `mapRunArn` | `ResourceNotFound` / `Resource not found: '<ARN>'` |

- `PENDING_REDRIVE`・`redriveFilter`・ARN の数の 3 つは `1 validation error detected:` が付かない。
- 無い版を付けた ARN（`…:stateMachine:<名前>:1`）はエラーにならず `[]`。
- `statusFilter` と `maxResults` を同時に誤ると、`2 validation errors detected: Value 'BAD' at 'statusFilter' …; Value '1001' at 'maxResults' …`。

## StopExecution

### 応答と、止めた後の見え方

応答は `{"stopDate": <epoch 秒の小数>}` だけ。`DescribeExecution` は `status` が `ABORTED`、`stopDate` は応答と同じ値で、`output` は無い。

| 渡した `error`・`cause` | `DescribeExecution` | `ExecutionAborted` の詳細 |
|---|---|---|
| 無し、両方 `null` | どちらのキーも無い | `{}` |
| `error` だけ、`cause` だけ | 渡したものだけ | 同じ |
| 両方 | 両方 | 両方 |
| 両方とも空文字列 | `""` のまま両方ある | `""` のまま両方ある |

長さは `error` が 256 文字、`cause` が 32,768 文字まで。超えると `ValidationException` で、値は文言に出ない:
`1 validation error detected: Value at 'error' failed to satisfy constraint: Member must have length less than or equal to 256`（`cause` は `32768`）。

### 終わった実行

**エラーにならず、200 で元の `stopDate` を返す。** 実行の状態・`error`・`cause`・履歴は変わらない。
`SUCCEEDED`・`FAILED` の実行と、一度止めた実行（2 回目に別の `error`・`cause` を渡しても最初のものが残る）で確かめた。`TIMED_OUT` では測っていない。

### 止めたときの履歴

どの場面でも、最後に `ExecutionAborted`（`previousEventId` は `0`）が 1 つ付くだけで、途中のステートの `…StateExited` や `TaskFailed` などは出ない。

| 止めた場面 | `ExecutionAborted` の直前のイベント |
|---|---|
| Wait の途中 | `WaitStateEntered` |
| Lambda の応答を待っている間 | `TaskStarted` |
| Retry の待ちの間 | `TaskFailed`（やり直しの `TaskScheduled` は出ない） |
| Inline の Map の子が待っている間 | 子の `WaitStateEntered`（`MapIterationAborted`・`MapStateAborted` は出ない） |
| Distributed の Map の子が待っている間 | `MapRunStarted`（`MapRunAborted`・`MapStateAborted` は出ない） |

Distributed の子の実行も `ABORTED` になる。渡した `error`・`cause` は子には伝わらず、子の `cause` は
`The map run execution [<Map Run の ARN>] which was managing this resource was aborted`、`error` は無い。
すでに呼んだ Lambda 関数が最後まで走るかは測っていない。

### 同じ名前での StartExecution

| いつ | 入力 | 結果 |
|---|---|---|
| 走っている間 | 同じ文字列 | 200。同じ `executionArn`（`startDate` も同じことは 2026-09-07 に実測。今回は比べていない） |
| 走っている間 | 空白だけ違う、別の値 | `ExecutionAlreadyExists` / `Execution Already Exists: '<ARN>'` |
| 止めた直後 | 同じ文字列 | `ExecutionAlreadyExists` |
| 止めた後（1 秒おいて） | 同じ文字列、別の値 | `ExecutionAlreadyExists` |

### エラー

ARN の誤りは[実行の ARN の形](#実行の-arn-の形)のとおり。`executionArn` が無ければ `ValidationException`（`Member must not be null`）、`error` が数値なら `SerializationException`。
`error` の長さの誤りは、ARN の形の誤り・無い実行より先に出る。

## DescribeExecution に付くほかのフィールド

- `inputDetails` はいつも、`outputDetails` は `output` があるときに付く: `{"__type": "com.amazonaws.swf.base.model#CloudWatchEventsExecutionDataDetails", "included": true}`。
- `redriveCount` は `0`。`redriveStatus` は `SUCCEEDED` なら `NOT_REDRIVABLE`（`redriveStatusReason` は `Execution is SUCCEEDED and cannot be redriven`）、
  `FAILED`・`TIMED_OUT`・`ABORTED` なら `REDRIVABLE`、Distributed の子の失敗と中止は `REDRIVABLE_BY_MAP_RUN`（この 2 つに `redriveStatusReason` は無い）。
  走っている実行では測っていない。
- Distributed の子には `mapRunArn` がある。

## Task の時間切れと、Lambda の失敗の `cause`

- Task の `TimeoutSeconds` の時間切れは、`error` が `States.Timeout` で、**`cause` は無い**。Catch が受け取る値は `{"Error":"States.Timeout","Cause":""}`（空文字列）。
- 関数の失敗の `cause` は、`lambda:invoke` では空白の無い JSON に詰め直してあり、関数の ARN を直に書いた Task では Lambda が返した本文のまま
  （`{"errorMessage": "boom", …}`）。
- 関数の ARN を直に書いた Task の出力も、Lambda が返した本文のまま。`lambda:invoke` の `Payload` は詰め直してある。
- 無い関数はどちらも `Lambda.ResourceNotFoundException`。`cause` の後ろの形が違う。
  - `lambda:invoke`: `Function not found: <関数の ARN>:$LATEST (Service: AWSLambda; Status Code: 404; Error Code: ResourceNotFoundException; Request ID: <ID>; Proxy: null)`
  - 関数の ARN: `Function not found: <関数の ARN>:$LATEST (Service: Lambda, Status Code: 404, Request ID: <ID>) (SDK Attempt Count: 1)`

## フィルタの型の違う比較

`Parameters` の `$.results[?(@.status=='failed')]`。エラーになるのは、**`status` が数値のときだけ**だった。

| 要素、または `results` | 結果 |
|---|---|
| 要素の `status` が `null`・真偽値・object・配列 | 一致しない（エラーにならない） |
| 要素の `status` が数値 | `States.Runtime` / `<前置き>Invalid comparison between different data types: $.results[?(@.status=='failed')]`。一致する要素が前後にあってもエラー |
| 要素が数値・文字列・`null`・配列 | 一致しない。中の配列までは見ない |
| `results` が object で、その `status` が数値 | 同じ `Invalid comparison …` |
| `results` が数値・真偽値 | `States.Runtime` / `<前置き>The JSONPath '…' specified for the field 'r.$' could not be found in the input '<入力>'`（`null`・文字列と同じ） |

1 回目の実測で原因を決められなかった混ざった配列のエラーは、`{"status": 1}` によるもの。

フィルタの手前のパスが途中で切れるとき（`$.a.b[?(@.status=='failed')]`）。

| `a` | 結果 |
|---|---|
| 無い | `[]` |
| `null`、文字列 | `States.Runtime`（could not be found） |

## Wait の書き方の誤り

どれも作成で弾かれる（`Invalid State Machine Definition: 'SCHEMA_VALIDATION_FAILED: …'`）。

| 定義 | 文言（`SCHEMA_VALIDATION_FAILED: ` の後） |
|---|---|
| `SecondsPath`・`TimestampPath` に `$$` のパス | `Value is not a Reference Path: Initial '$' must be followed by '.' or '[' at /States/A/SecondsPath` |
| `SecondsPath` が `s`（`$` で始まらない） | `Value is not a Reference Path: Reference path didn't start with '$' at /States/A/SecondsPath` |
| `SecondsPath` が `$.a[*]` | `Value is not a Reference Path: '[' must be followed by ' or '[' at /States/A/SecondsPath` |
| 待ちの指定が 2 つ | `There should only be one of the following fields: [SecondsPath, Seconds, TimestampPath, Timestamp] at /States/A` |
| 待ちの指定が無い | `This object should have only one of the following fields: [SecondsPath, Seconds, TimestampPath, Timestamp] at /States/A` |
| `Timestamp` が `abc` | `String does not match RFC3339 timestamp at /States/A/Timestamp` |
| `Retry`、`Parameters` | `Field 'Retry' is not supported at /States/A` |
| `Next` も `End` も無い | `This object should have only one of the following fields: [Next, End] at /States/A`。続けて `, MISSING_END_STATE: Workflow has no terminal state at null` |

`InputPath` と `SecondsPath` を組み合わせた結果は測っていない。
