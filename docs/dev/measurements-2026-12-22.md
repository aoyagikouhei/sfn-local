# 実測: Choice・Wait・Map・フィルタ・Fail・States.JsonToString（2026-12-22）

本物の Step Functions（STANDARD、JSONPath）で測った結果。文書に書かれていない振る舞いを、推測で埋めないために測った（#2）。

- 測り方: [`tools/measure/issue-2.py`](../../tools/measure/issue-2.py)。定義と入力はスクリプトの `define_*` にあり、下の表の
  「件」はスクリプトの `<定義>/<ケース>` の名前。`python3 tools/measure/issue-2.py plan` で一覧が出る。
- 件数: 254 件（実行した 222 件と、定義が作成で弾かれて実行していない 32 件）。未測定 0 件。1 つのアカウントで 1 回だけ流した結果で、日やリージョンによる違いは見ていない。
- これは本物の記録で、sfn-local の今の挙動ではない。今の挙動は [asl.md](../asl.md) と [caveats.md](../caveats.md) にある。

## 書き方

`cause` の多くは次の前置きで始まる。下の表では `<前置き>` と略す（最後に空白が 1 つ）。

```
An error occurred while executing the state '<ステート名>' (entered at the event id #<n>). 
```

`<n>` は、そのステートの `…StateEntered` イベントの `id`。最初のステートなら 2、Parallel の枝の最初のステートなら 4 だった。

`<入力>` は、その場の入力の JSON。`StartExecution` に渡した文字列の空白がそのまま残る（`{"x": 1}`）。

## 要点

文書や、それまでの読みと違った点。

1. **フィルタの 0 件は空の配列。** エラーにならない。1 件でも配列。フィルタを掛ける先のフィールドが無くても空の配列（`null` と文字列はエラー）。
2. **Choice でどれにも合わず `Default` も無いとき、`error` は `States.Runtime`。** `States.NoChoiceMatched` ではない。
3. **`$.a[0]` は、`a` が空の配列ならエラーでなく `null`。** 一方、Choice の `IsPresent` では「無い」になる。
4. **Wait の `SecondsPath` は、文字列の `"1"` を受け付け、`1.0` を断る。** 100,000,000 も受け付けて待ち始める。
5. **Map の `ItemsPath` の先が無いときだけ、`error` が `States.ReferencePathConflict`。** Inline で、外側の Parallel の `States.ALL` では拾えなかった。
6. **Distributed の Map で子が失敗すると、STANDARD の子は止められ、EXPRESS の子は最後まで走って親もそれを待つ。**
7. **Distributed の `ItemsPath` は object も受け付け、`{"Key", "Value"}` の配列になる。**
8. **object のキーは入力の順のまま**（`States.JsonToString` も、テンプレートの出力も）。

## 解決しないパス（対照）

| 場所 | 入力 | 結果 |
|---|---|---|
| `Parameters` の `"r.$": "$.a.b"` | `{"x": 1}`、`{"a": 1}` | `States.Runtime` / `<前置き>The JSONPath '$.a.b' specified for the field 'r.$' could not be found in the input '<入力>'` |
| 同じ | `{"a": {"b": null}}` | 成功、`{"r":null}` |
| `InputPath`・`OutputPath` の `$.a` | `{"x": 1}` | `States.Runtime` / `<前置き>Invalid path '$.a' : No results for path: $['a']`（`'$.a'` の後ろに空白） |
| `Parameters` の `$.a[0]` | `{"a": []}` | 成功、`{"r":null}` |
| 同じ | `{"a": 1}` | `States.Runtime` / 1 行目と同じ文言（パスは `$.a[0]`） |

## 1. フィルタとワイルドカード

`Parameters` の `$.results[?(@.status=='failed')]`（件 `f-param`）。

| `results` | 結果 |
|---|---|
| 一致 0 件、空の配列 | `[]` |
| 一致 1 件 | 要素が 1 つの配列 |
| 一致 2 件 | 元の順の配列 |
| フィールド `results` が無い | `[]` |
| `null`、文字列 | `States.Runtime` / `<前置き>The JSONPath '…' specified for the field 'r.$' could not be found in the input '<入力>'` |
| object で、それ自身の `status` が `failed` | その object 1 つの配列 |
| object で、中の object の `status` が `failed` | `[]`（中までは見ない） |
| `status` を持たない要素がある | その要素は一致しない（全部に無ければ `[]`） |
| `[1, "failed", null, {"status": 1}, {"status": "failed"}]` | `States.Runtime` / `<前置き>Invalid comparison between different data types: $.results[?(@.status=='failed')]` |

最後の行は、どの要素が原因かを切り分けていない（文言からは `{"status": 1}` との比較と読める）。

ほかの書き方。入力は一致 0 件・1 件・複数件と、空の配列。

| 書き方 | 結果 |
|---|---|
| フィルタの後ろに `.name` | 名前の配列。0 件なら `[]` |
| フィルタの後ろに `[0]` | 0 件なら `[]`、1 件以上なら `States.Runtime`（could not be found）。最初の 1 件は取れない |
| `States.ArrayLength(<フィルタ>)` | 件数。0 件なら `0` |
| `$.results[*]` | 全要素の配列。空の配列・フィールドが無い・配列でない（文字列）は、どれも `[]` |
| `$.results[*].name` | 持っている要素の分だけの配列。無ければ `[]` |
| `$..name` | 名前の配列。無ければ `[]` |
| `InputPath`・`OutputPath` にフィルタ | 使える。0 件なら `[]` |
| Choice の `Variable` にフィルタ（後ろに `[0]` を付けても） | 作成で弾かれる: `SCHEMA_VALIDATION_FAILED: Value is not a Reference Path: '[' must be followed by ' or '[' at /States/A/Choices[0]/Variable` |
| Map の `ItemsPath` にフィルタ | 同じ文言で弾かれる（位置は `/States/M/ItemsPath`） |
| Choice の `Variable` が `$.failed[0]` で `IsPresent: true` | `{"failed": []}` と、`failed` が無いときは `Default` へ。`{"failed": [1]}` は一致 |

## 2. Choice でどれにも合わず Default も無い

`States.Runtime` / `<前置き>Failed to transition out of the state. The state does not point to a next state.`

Parallel で包み、`Catch` に `States.ALL` を書いても `States.NoChoiceMatched` を書いても拾えず、実行ごと失敗した。

## 3. Choice の Variable が解決できない・型が違う

- **解決できないとき**: `Default` の有無によらず、`States.Runtime` / `<前置き>Invalid path '$.x': The choice state's condition path references an invalid value.`
  - `StringEquals`・`NumericEquals`・`BooleanEquals`・`TimestampEquals`・`IsNull`・`IsString`・`IsNumeric`・`IsBoolean`・`IsTimestamp` で同じ。
    `IsPresent` だけがエラーにならない。入力が object でないとき（`[1]`）も同じ文言。
  - `StringEqualsPath` の比べる相手が無いときも同じで、文言のパスは相手の方（`$.y`）。
  - 外側の Parallel の `States.ALL` では拾えない。
- **型が違うとき**: エラーにならず、一致しない。`StringEquals` に `null`・数値・真偽値・配列・object、`NumericEquals: 1` に `"1"`、
  `BooleanEquals: true` に `"true"`、`TimestampEquals` に `"abc"`、`StringEqualsPath` で相手だけ・両方が数値のとき。
- `NumericEquals: 1` は `1.0` に一致する。`TimestampEquals` は時差の表記が違っても同じ時刻なら一致する。
- `And`・`Or` は左から見て、決まったところで止まる。`And: [IsPresent, StringEquals]` は、値が無くてもエラーにならない。
  `Or` は、1 つ目で一致すれば 2 つ目のパスが無くてもよく、1 つ目のパスが無ければエラー。
- `Not` は、型が違って一致しないものを一致にする。パスが無ければエラー。

## 4. Wait

`SecondsPath: "$.s"`（件 `w-seconds`）。失敗はどれも `States.Runtime` で、外側の Parallel の `States.ALL` では拾えない（負の値と、無いときで確認）。
`<値>` は、文字列なら引用符を付けずに出る（`$.s == abc`）。`TimestampPath` でも同じ。

| `s` | 結果 |
|---|---|
| `1`、文字列の `"1"` | 1 秒待って成功 |
| `0` | 待たずに成功 |
| 無い | `<前置き>The SecondsPath parameter does not reference an input value: $.s` |
| `null`、`"abc"`、`1.5`、`1.0`、`1e0`、`true`、`[1]`、`100000000000000000000` | `<前置き>The SecondsPath parameter cannot be parsed as a long value: $.s == <値>`（`1e0` は `1.0` と出る） |
| `-1` | `<前置き>The SecondsPath parameter references a negative value: $.s == -1` |
| `99999999`、`100000000` | 待ち始める（6 秒で止めたので、その先は見ていない） |

`TimestampPath: "$.t"`（件 `w-timestamp`）。

| `t` | 結果 |
|---|---|
| 過去の時刻（`Z`、`+09:00`） | 待たずに成功 |
| 無い | `<前置き>The TimestampPath parameter does not reference an input value: $.t` |
| 数値、`"abc"`、時差の無い時刻 | `<前置き>The TimestampPath parameter does not reference a valid ISO-8601 extended offset date-time format string: $.t == <値>` |

定義に直に書いた `Seconds` は、`0` と `99999999` が通り、ほかは作成で弾かれる（`at /States/A/Seconds`）。

| `Seconds` | 文言 |
|---|---|
| `-1` | `SCHEMA_VALIDATION_FAILED: Minimum value is 0` |
| `1.5`、`"1"` | `SCHEMA_VALIDATION_FAILED: Expected value of type Integer` |
| `100000000` | `SCHEMA_VALIDATION_FAILED: Maximum value is 99999999` |

Wait の出力は、渡した入力の文字列そのまま（`{"s": 1}` の空白が残る）。Pass のテンプレートを通すと、空白の無い形になる。

## 5. Map の ItemsPath

`ItemsPath: "$.a"`。この節の `cause` には `<前置き>` が付かない。

| `a` | Inline | Distributed |
|---|---|---|
| 無い | `States.ReferencePathConflict` / `Unable to apply step "a" to input <入力>` | 同じ |
| `null`、文字列、数値 | `States.Runtime` / `Reference path "$.a" must point to array.` | `States.Runtime` / `Reference path "$.a" must point to array or object.` |
| object `{"k": 1}` | 上と同じエラー | 成功。要素は `{"Key":"k","Value":1}` |
| `[]` | `[]` | `[]` |

`ItemsPath` を書かないときは `$` として同じに扱う（文言のパスも `$`）。
Inline の「無い」と「文字列」は、外側の Parallel の `States.ALL` でも拾えなかった。Map 自身の `Catch` では測っていない。

## 6. Distributed の Map で子が失敗したときの親

| しきい値 | 子 | 親 |
|---|---|---|
| 既定 | 1 つでも失敗 | `States.ExceedToleratedFailureThreshold` / `The specified tolerated failure threshold was exceeded` |
| `ToleratedFailureCount: 1` | 1 つ失敗 | 成功 |
| 同じ | 2 つ失敗 | 上と同じ失敗 |
| `ToleratedFailurePercentage: 50` | 2 つのうち 1 つ失敗 | 成功（ちょうど 50% は超えていない） |
| 同じ | 2 つとも失敗 | 上と同じ失敗 |

- 子のエラー名と `cause` は、親の `error`・`cause` のどこにも出ない。子が 1 つでも、全部失敗でも、EXPRESS の子でも文言は同じ。
- 許した失敗は、結果の配列のその位置に `{"Status":"FAILED","Error":"ChildError","Cause":"child cause"}` として入る。
- Map 自身の `Catch` の `States.ALL` で拾える。渡る値は `{"Error": "States.ExceedToleratedFailureThreshold", "Cause": "The specified …"}`。
- Inline の Map では、子の `Error` と `Cause` がそのまま親のものになる。

## 7. ほかの実行中の子が止まるか

1 つがすぐ失敗し、ほかは 25 秒待つ。

| 形 | ほかの子 | 親 |
|---|---|---|
| Distributed、STANDARD の子 | 失敗の約 0.4 秒後に `ABORTED`。`error` は無し、`cause` は `The map run execution [<Map Run の ARN>] which was managing this resource was aborted` | 約 2 秒で失敗 |
| Distributed、EXPRESS の子 | 最後まで走って `SUCCEEDED` | 子の終わりを待ち、約 26 秒で失敗 |
| Inline | 待たない（残りの子のイベントは出ずに終わる） | すぐ失敗 |

`MaxConcurrency: 1` で `[失敗, 成功, 成功]` を流すと、失敗のあとに 2 つ目の子が 1 つ始まって成功し、3 つ目は始まらなかった
（Map Run の件数は `failed` 1・`succeeded` 1・`pending` 1）。親は約 11 秒で失敗した。1 回だけの結果で、何件まで始まるかは決まっていないと見る。

## 8. 子の中のコンテキストオブジェクト

| | Distributed の子のステート | Inline の子のステート |
|---|---|---|
| `$$.Execution.Id` | 子の実行の ARN（`…:execution:<ステートマシン名>/<Label>:<子の名前>`） | 親の実行 |
| `$$.Execution.Name` | 子の名前（UUID） | 親の実行 |
| `$$.Execution.Input` | 子の入力（`ItemSelector` の結果。無ければ要素） | 親の入力 |
| `$$.Execution.StartTime` | 子の開始時刻 | 親の実行 |
| `$$.StateMachine.Id` | `…:stateMachine:<ステートマシン名>/<Label>` | 親と同じ |
| `$$.StateMachine.Name` | `<ステートマシン名>`（`/<Label>` は付かない） | 親と同じ |
| `$$.State.Name` | 子のステート | 子のステート |
| `$$.Map` | 無い | 無い |

- 子のステートで `$$.Map.Item.Index` を参照すると `States.Runtime`（文言は could not be found で、`<入力>` にはコンテキストオブジェクトの
  JSON が入る）。Distributed ではその子が失敗し、親は 6 の失敗になる。Inline では実行ごと `States.Runtime` で失敗し、
  `<前置き>` の名前と番号は子のステートのもの（要素 2 つで `'A'`、`#6`。`x-inline-index`）。
- `ItemSelector` の中は、どちらの形でも親の実行と Map ステートを指し、`$$.Map.Item.Index`（0 から）と `$$.Map.Item.Value` がある。
  Distributed ではさらに `$$.Map.Item.Source` が `"STATE_DATA"`。
- `Label` を書かなければ UUID になる。EXPRESS の子の `Id` は `…:express:<ステートマシン名>/<Label>:<子の名前>:<UUID>`。
- `$$.Execution` には `RedriveCount`（`0`）もある。`$$.State.RetryCount` は Map ステートにはあり、Pass ステートには無かった。
- `$$` を丸ごと出したときのキーの順は `Execution`（`Id`・`Input`・`StartTime`・`Name`・`RoleArn`・`RedriveCount`）、`StateMachine`（`Id`・`Name`）、
  `State`（`Name`・`EnteredTime`・`RetryCount`）、`Map`。EXPRESS の子だけは、`StartTime` が `RoleArn` の後ろだった。

## 9. Fail の CausePath・ErrorPath

`CausePath: "$.v"`。`ErrorPath` でも、文言の `CausePath` が `ErrorPath` になるだけで同じ。失敗はどれも `States.Runtime`。

| `v` | 結果 |
|---|---|
| `"text"` | そのまま `cause` になる |
| 無い | `<前置き>The JSONPath '$.v' specified for the field 'CausePath' could not be found in the input '<入力>'` |
| `null`、数値、真偽値、object、配列 | `<前置き>The value referenced by CausePath must be a string, but the value was: <値の JSON>`（空白の無い形） |
| `""` | `cause` は `""`。`ErrorPath` のときは `DescribeExecution` に `error` が出ない |

- 両方がおかしければ `ErrorPath` の方の文言になる。
- 外側の Parallel の `States.ALL` は、Fail の `Error`・`Cause` なら拾い、パスのエラー（`States.Runtime`）は拾わない。
- `Error` も `Cause` も無い Fail を拾うと、`{"Error":null,"Cause":null}` が渡る（キーは省かれない）。
- `States.Format('x{}', $.v)` と `States.JsonToString($.v)` も書ける。中のパスが無ければ
  `<前置き>The function 'States.JsonToString($.v)' had the following error: The JsonPath argument for the field '$.v' could not be found in the input '<入力>'`。

## 10. States.JsonToString の出力

- 空白は入らない。キーは入力の順のまま（`b, a, 10, 9, B, あ`）。
- 非 ASCII はエスケープしない（絵文字、U+2028、U+2029、U+00A0、U+007F、U+0080、U+FEFF）。`/`・`<`・`>`・`&`・`'` もそのまま。
- エスケープするのは `\"`、`\\`、`\n`、`\r`、`\t`、`\b`、`\f` と、ほかの制御文字の `\u0000`・`\u0001`・`\u001B`（16 進は大文字）。
- 文字列は引用符が付く（`"s"` → `"\"s\""`）。`null` は `null`、`{}`・`[]` もそのまま。
- パスが無ければ 9 の最後と同じ `States.Runtime`。

数の書き方。

| 入力 | 出力 |
|---|---|
| `1`、`12345678901`、`9007199254740993`、`100000000000000000000` | そのまま |
| `1.0`、`1.10` | `1.0`、`1.1` |
| `1e3`、`1E+3` | `1000.0` |
| `1.5e-7`、`1e-7` | `1.5E-7`、`1.0E-7` |
| `1e21`、`1e25` | `1.0E21`、`1.0E25` |
| `-0`、`-0.0` | `0`、`-0.0` |
| `1.234567890123456789` | そのまま。同じ値を関数を通さず出力すると `1.2345678901234567` |

最後の行のほかは、実行の `output` に出る数も同じ書き方になる。

## 11. IsPresent と null

`{"x": null}` は「ある」。`IsPresent: true` は一致し、`false` は一致しない。空文字列も「ある」。
途中が `null` や文字列のパス（`{"x": null}` に `$.x.y`）は「無い」で、エラーにならない。

## 12. Choice の InputPath・OutputPath

- 規則の `Variable` は、`InputPath` を掛けた後の値を見る。
- 次のステートの入力は、`InputPath` を掛けた値に `OutputPath` を掛けたもの。`Default` で進むときも `OutputPath` は効く。
- `OutputPath: null` なら `{}`。`OutputPath` の先が無ければ `States.Runtime` / `<前置き>Invalid path '$.nothing' : No results for path: $['nothing']`。

## 13. Choice の形の誤り

どれも作成（`CreateStateMachine`）が 400 の `InvalidDefinition` を返す。`message` は `Invalid State Machine Definition: '<誤り>, <誤り>…'` で、
1 つの定義の誤りがまとめて並ぶ。

| 定義 | 誤り（`SCHEMA_VALIDATION_FAILED: ` に続く部分） |
|---|---|
| `Retry`・`Catch`・`Parameters`・`ResultSelector`・`ResultPath`・`Next`・`End`・知らないフィールド | `Field 'Retry' is not supported at /States/A` |
| `Choices` が無い | `These fields are required: [Choices] at /States/A` |
| `Choices` が空 | `Value cannot be empty at /States/A/Choices` |
| `Choices` が object | `Expected value of type [ARRAY] at /States/A/Choices` |
| 規則が文字列 | `Expected value of type [OBJECT] at /States/A/Choices[0]` |
| 比較が無い | `This object should have only one of the following fields: [<比較の名前の一覧>] at /States/A/Choices[0]` |
| 比較が 2 つ | `There should only be one of the following fields: [<比較の名前の一覧>] at /States/A/Choices[0]` |
| `Variable` が無い | `The object must have only one of the following fields, [And, Or, Not, Variable, Condition] at /States/A/Choices[0]` |
| `Next` が無い | `These fields are required: [Next] at /States/A/Choices[0]` |
| `StringEquals` が数値 | `Expected value of type [STRING] at /States/A/Choices[0]/StringEquals` |
| `IsPresent` が文字列 | `Expected value of type Boolean at /States/A/Choices[0]/IsPresent` |
| 知らない比較 | `Field 'StringIs' is not supported at /States/A/Choices[0]` と、「比較が無い」の誤り |

- 配列の位置は `Choices[0]` の形で書く（`Choices/0` ではない）。
- `Choices` が読めないために届かなくなったステートは、`MISSING_TRANSITION_TARGET: State "Hit" is not reachable. at /States/Hit` が
  後ろに続く（届かないステートごとに 1 つ。`Choices` が object のときは、`Default` の先の `Miss` の分も出た）。規則が文字列か `Next` が無いときは、その前に `MISSING_TRANSITION_TARGET: Missing transition pointer at /States/A/Choices[0]/Next` も出る。
