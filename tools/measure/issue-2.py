#!/usr/bin/env python3
"""issue #2: ASL の、文書に書かれていない振る舞いを本物の Step Functions で測る。

使い方:
  AWS_PROFILE=<プロファイル> AWS_REGION=<リージョン> python3 tools/measure/issue-2.py
  python3 tools/measure/issue-2.py plan                # AWS を呼ばずに、作るものと流すものの一覧を出す
  python3 tools/measure/issue-2.py cleanup <run-dir>   # 途中で落ちて残ったものを消す

- 要るもの: python3（標準ライブラリだけ）、aws CLI v2（認証情報の取り出しと、STS・IAM の呼び出しに使う）。
- 作るもの: 名前が sfnlocal-measure-<日時>- で始まる STANDARD のステートマシンと、IAM ロール 1 つ（Distributed の Map が
  子の実行を始めるのに要る。インラインのポリシーは、この名前のステートマシンと実行だけに絞る）。最後に全部消す。
  ロールを作れない環境では、同じ許可を持つロールを ROLE_ARN で渡す（そのロールは消さない）。
- 出力: $HOME/sfn-local-measurements/issue-2/run-<日時>/。summary.md はアカウント ID とリージョンを伏せてある。
  raw/ は伏せていない。
- Lambda・S3 は使わない。
"""

import datetime
import hashlib
import hmac
import http.client
import json
import os
import random
import signal
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

PREFIX = "sfnlocal-measure-"
PARALLEL = 16  # 同時に出す呼び出しの数
ATTEMPTS = 7  # スロットリングなどで 1 つの呼び出しを試す回数
FAILSAFE_SECONDS = 120  # 消し忘れても残らないよう、全部の定義に付ける TimeoutSeconds
DEADLINE = 50  # 1 つの実行を待つ上限（秒）
WAIT_DEADLINE = 6  # Wait が受け付けられて待ち始めたとみなすまでの秒数
TERMINAL = {"SUCCEEDED", "FAILED", "TIMED_OUT", "ABORTED"}
MASKED_ACCOUNT = "123456789012"


# ---------------------------------------------------------------- 測る項目

ITEMS = {
    0: "対照: 解決しない参照パス（sfn-local の今の文言は `Invalid path '<path>': No results`）",
    1: "フィルタとワイルドカードの 0 件・1 件・複数件",
    2: "Choice でどれにも合わず Default も無いとき",
    3: "Choice の Variable が解決できない・型が違うとき",
    4: "Wait の SecondsPath・TimestampPath の先がおかしいとき",
    5: "Map の ItemsPath の先が無い・配列でないとき",
    6: "Distributed の Map で子が失敗したときの親",
    7: "6 で、ほかの実行中の子が止まるか",
    8: "Distributed の子の中のコンテキストオブジェクト",
    9: "Fail の CausePath・ErrorPath の先がおかしいとき",
    10: "States.JsonToString の出力の形",
    11: "Choice の IsPresent で値が null のとき",
    12: "Choice の InputPath・OutputPath が次のステートの入力にどう効くか",
    13: "Choice に書けないフィールドや、形の違う規則の断り方",
}

machines = {}  # キー -> 定義
runs = []  # {item, id, machine, input（JSON の文字列）, deadline, children}


def machine(key, start, **states):
    machines[key] = {"StartAt": start, "TimeoutSeconds": FAILSAFE_SECONDS, "States": states}


def run(item, key, deadline=DEADLINE, children=False, **inputs):
    """inputs は <ケース名>=<入力>。文字列はそのまま JSON の本文として送る（数の書き方を保つため）。"""
    for name, value in inputs.items():
        text = value if isinstance(value, str) else json.dumps(value)
        runs.append({"item": item, "id": f"{key}/{name}", "machine": key, "input": text,
                     "deadline": deadline, "children": children})


def caught(key, state, helpers=None, errors=("States.ALL",)):
    """state を Parallel に入れて Catch で受ける。拾えたら出力が {"caught": {"Error", "Cause"}, ...} になる。"""
    machine(key, "P",
            P={"Type": "Parallel", "Branches": [{"StartAt": "A", "States": {"A": state, **(helpers or {})}}],
               "Catch": [{"ErrorEquals": list(errors), "ResultPath": "$.caught", "Next": "Caught"}], "End": True},
            Caught={"Type": "Pass", "End": True})


def passing(**fields):
    return {"Type": "Pass", **fields, "End": True}


HIT = {"Hit": passing(Result="hit")}
MISS = {"Miss": passing(Result="default")}
FILTER = "$.results[?(@.status=='failed')]"


def results(*statuses):
    return {"results": [{"name": f"n{i}", "status": s} for i, s in enumerate(statuses)]}


def define_paths():
    machine("p-param", "A", A=passing(Parameters={"r.$": "$.a.b"}))
    run(0, "p-param", missing={"x": 1}, parent_not_object={"a": 1}, null_value={"a": {"b": None}})
    machine("p-input", "A", A=passing(InputPath="$.a"))
    run(0, "p-input", missing={"x": 1})
    machine("p-output", "A", A=passing(OutputPath="$.a"))
    run(0, "p-output", missing={"x": 1})
    machine("p-index", "A", A=passing(Parameters={"r.$": "$.a[0]"}))
    run(0, "p-index", empty={"a": []}, not_array={"a": 1})

    three = {"none": results("ok", "ok"), "one": results("ok", "failed"), "many": results("failed", "ok", "failed")}
    machine("f-param", "A", A=passing(Parameters={"r.$": FILTER}))
    run(1, "f-param", **three, empty_array={"results": []}, key_missing={"x": 1}, results_null={"results": None},
        results_string={"results": "failed"}, results_object={"results": {"name": "n", "status": "failed"}},
        results_object_of_objects={"results": {"k": {"name": "n", "status": "failed"}}},
        some_without_status={"results": [{"name": "a"}, {"name": "b", "status": "failed"}]},
        all_without_status={"results": [{"name": "a"}]},
        mixed_types={"results": [1, "failed", None, {"status": 1}, {"status": "failed"}]})
    for key, path in {
        "f-field": FILTER + ".name",
        "f-index": FILTER + "[0]",
        "f-length": f"States.ArrayLength({FILTER})",
        "f-star": "$.results[*]",
        "f-star-field": "$.results[*].name",
        "f-deep": "$..name",
    }.items():
        machine(key, "A", A=passing(Parameters={"r.$": path}))
        run(1, key, **three, empty_array={"results": []})
    run(1, "f-star", key_missing={"x": 1}, not_array={"results": "s"})
    run(1, "f-star-field", some_without_name={"results": [{"x": 1}, {"name": "b"}]}, none_with_name={"results": [{"x": 1}]})
    machine("f-inputpath", "A", A=passing(InputPath=FILTER))
    run(1, "f-inputpath", **three)
    machine("f-outputpath", "A", A=passing(OutputPath=FILTER))
    run(1, "f-outputpath", **three)
    machine("f-itemspath", "M", M=inline_map(FILTER, {"A": passing()}))
    run(1, "f-itemspath", **three)
    # 「失敗が 0 件か」を分ける典型の書き方。
    machine("f-present", "A",
            A={"Type": "Choice", "Choices": [{"Variable": "$.failed[0]", "IsPresent": True, "Next": "Hit"}],
               "Default": "Miss"}, **HIT, **MISS)
    run(1, "f-present", empty={"failed": []}, one={"failed": [1]}, missing={"x": 1})
    for key, path in {"f-choice": FILTER, "f-choice-index": FILTER + "[0]"}.items():
        choice_machine(key, {"Variable": path, "IsPresent": True})
        run(1, key, **three)


def choice(rule, default=True):
    state = {"Type": "Choice", "Choices": [{**rule, "Next": "Hit"}]}
    if default:
        state["Default"] = "Miss"
    return state


def choice_machine(key, rule, default=True):
    machine(key, "A", A=choice(rule, default), **HIT, **(MISS if default else {}))


def define_choice():
    rule = {"Variable": "$.x", "StringEquals": "a"}
    choice_machine("c-nodefault", rule, default=False)
    run(2, "c-nodefault", hit={"x": "a"}, no_match={"x": "b"})
    caught("c-nodefault-all", choice(rule, default=False), HIT)
    run(2, "c-nodefault-all", no_match={"x": "b"})
    caught("c-nodefault-name", choice(rule, default=False), HIT, errors=["States.NoChoiceMatched"])
    run(2, "c-nodefault-name", no_match={"x": "b"})

    choice_machine("c-string", rule)
    run(3, "c-string", hit={"x": "a"}, no_match={"x": "b"}, missing={"y": 1}, null={"x": None}, number={"x": 1},
        bool={"x": True}, array={"x": ["a"]}, object={"x": {"a": 1}}, input_not_object="[1]")
    run(3, "c-nodefault", missing={"y": 1}, number={"x": 1})
    caught("c-string-all", choice(rule), {**HIT, **MISS})
    run(3, "c-string-all", missing={"y": 1})
    choice_machine("c-stringpath", {"Variable": "$.x", "StringEqualsPath": "$.y"})
    run(3, "c-stringpath", hit={"x": "a", "y": "a"}, y_missing={"x": "a"}, y_number={"x": "a", "y": 1},
        both_number={"x": 1, "y": 1})
    choice_machine("c-numeric", {"Variable": "$.x", "NumericEquals": 1})
    run(3, "c-numeric", string={"x": "1"}, decimal='{"x": 1.0}', missing={"y": 1})
    choice_machine("c-boolean", {"Variable": "$.x", "BooleanEquals": True})
    run(3, "c-boolean", string={"x": "true"}, missing={"y": 1})
    choice_machine("c-timestamp", {"Variable": "$.x", "TimestampEquals": "2020-01-01T00:00:00Z"})
    run(3, "c-timestamp", not_timestamp={"x": "abc"}, other_offset={"x": "2020-01-01T09:00:00+09:00"}, missing={"y": 1})
    choice_machine("c-ispresent", {"Variable": "$.x", "IsPresent": True})
    choice_machine("c-ispresent-false", {"Variable": "$.x", "IsPresent": False})
    choice_machine("c-ispresent-nested", {"Variable": "$.x.y", "IsPresent": True})
    for key in ["c-ispresent", "c-ispresent-false"]:
        run(11, key, null={"x": None}, missing={"y": 1}, empty_string={"x": ""})
    run(11, "c-ispresent-nested", null={"x": {"y": None}}, parent_null={"x": None}, parent_string={"x": "s"})
    for test in ["IsNull", "IsString", "IsNumeric", "IsBoolean", "IsTimestamp"]:
        choice_machine(f"c-{test.lower()}", {"Variable": "$.x", test: True})
        run(3, f"c-{test.lower()}", missing={"y": 1}, null={"x": None})
    choice_machine("c-and", {"And": [{"Variable": "$.x", "IsPresent": True}, rule]})
    run(3, "c-and", missing={"y": 1})
    choice_machine("c-or", {"Or": [rule, {"Variable": "$.y", "StringEquals": "b"}]})
    run(3, "c-or", first_missing={"y": "b"}, second_missing={"x": "a"})
    choice_machine("c-not", {"Not": rule})
    run(3, "c-not", missing={"y": 1}, number={"x": 1})


def define_choice_paths():
    # 出力の from で、どの値に OutputPath が掛かったかが分かる。x が "a" なのは InputPath の先だけ。
    given = {"x": "raw", "from": "raw", "b": {"from": "raw.b"},
             "a": {"x": "a", "from": "raw.a", "b": {"from": "raw.a.b"}}}
    rule = {"Variable": "$.x", "StringEquals": "a"}
    for key, paths in {
        "o-both": {"InputPath": "$.a", "OutputPath": "$.b"},
        "o-input": {"InputPath": "$.a"},
        "o-output": {"OutputPath": "$.b"},
        "o-output-null": {"OutputPath": None},
        "o-output-missing": {"OutputPath": "$.nothing"},
    }.items():
        state = {**choice(rule), **paths}
        machine(key, "A", A=state, Hit=passing(Parameters={"to": "hit", "input.$": "$"}),
                Miss=passing(Parameters={"to": "default", "input.$": "$"}))
        run(12, key, run=given)


def define_choice_rejected():
    rule = {"Variable": "$.x", "StringEquals": "a", "Next": "Hit"}
    retry = [{"ErrorEquals": ["States.ALL"]}]
    fields = {"Retry": retry, "Catch": [{**retry[0], "Next": "Miss"}], "Parameters": {"k": 1},
              "ResultSelector": {"k": 1}, "ResultPath": "$.r", "Next": "Miss", "End": True, "Unknown": 1}
    cases = {f"field-{name.lower()}": {"Choices": [rule], name: value} for name, value in fields.items()}
    cases |= {
        "choices-missing": {},
        "choices-empty": {"Choices": []},
        "choices-object": {"Choices": {}},
        "rule-string": {"Choices": ["x"]},
        "rule-no-operator": {"Choices": [{"Variable": "$.x", "Next": "Hit"}]},
        "rule-two-operators": {"Choices": [{**rule, "IsPresent": True}]},
        "rule-no-variable": {"Choices": [{"StringEquals": "a", "Next": "Hit"}]},
        "rule-no-next": {"Choices": [{"Variable": "$.x", "StringEquals": "a"}]},
        "rule-string-number": {"Choices": [{**rule, "StringEquals": 1}]},
        "rule-ispresent-string": {"Choices": [{"Variable": "$.x", "IsPresent": "true", "Next": "Hit"}]},
        "rule-unknown": {"Choices": [{"Variable": "$.x", "StringIs": "a", "Next": "Hit"}]},
    }
    for name, fields in cases.items():
        machine(f"r-{name}", "A", A={"Type": "Choice", **fields, "Default": "Miss"}, **HIT, **MISS)
        run(13, f"r-{name}", run={"x": "a"})


def define_wait():
    seconds = {"Type": "Wait", "SecondsPath": "$.s", "End": True}
    machine("w-seconds", "A", A=seconds)
    run(4, "w-seconds", deadline=WAIT_DEADLINE, control_1={"s": 1}, zero={"s": 0}, missing={"x": 1}, null={"s": None},
        string_number={"s": "1"}, string={"s": "abc"}, decimal='{"s": 1.5}', decimal_whole='{"s": 1.0}',
        exponent='{"s": 1e0}', negative={"s": -1}, bool={"s": True}, array={"s": [1]}, max={"s": 99999999},
        over_max={"s": 100000000}, over_i64='{"s": 100000000000000000000}')
    caught("w-seconds-all", seconds)
    run(4, "w-seconds-all", negative={"s": -1}, missing={"x": 1})
    machine("w-timestamp", "A", A={"Type": "Wait", "TimestampPath": "$.t", "End": True})
    run(4, "w-timestamp", deadline=WAIT_DEADLINE, past={"t": "2020-01-01T00:00:00Z"}, missing={"x": 1}, number={"t": 1},
        string={"t": "abc"}, no_offset={"t": "2020-01-01T00:00:00"}, offset={"t": "2020-01-01T09:00:00+09:00"})
    # 定義に直に書いた値。作成（CreateStateMachine）で弾かれるかを見る。
    for name, value in {"zero": 0, "negative": -1, "decimal": 1.5, "string": "1"}.items():
        machine(f"w-literal-{name}", "A", A={"Type": "Wait", "Seconds": value, "End": True})
        run(4, f"w-literal-{name}", deadline=WAIT_DEADLINE, run={})
    for name, value in {"max": 99999999, "over-max": 100000000}.items():
        machine(f"w-literal-{name}", "A", A={"Type": "Wait", "Seconds": value, "End": True})
        run(4, f"w-literal-{name}", deadline=WAIT_DEADLINE, run={})


def inline_map(items_path, states, start="A", **fields):
    path = {"ItemsPath": items_path} if items_path else {}
    return {"Type": "Map", **path, **fields, "End": True,
            "ItemProcessor": {"ProcessorConfig": {"Mode": "INLINE"}, "StartAt": start, "States": states}}


def distributed_map(items_path, states, start="A", child="STANDARD", **fields):
    path = {"ItemsPath": items_path} if items_path else {}
    return {"Type": "Map", **path, **fields, "End": True,
            "ItemProcessor": {"ProcessorConfig": {"Mode": "DISTRIBUTED", "ExecutionType": child},
                              "StartAt": start, "States": states}}


def define_map():
    bad = {"missing": {"x": 1}, "null": {"a": None}, "string": {"a": "s"}, "number": {"a": 1}, "object": {"a": {"k": 1}},
           "empty": {"a": []}, "two": {"a": [1, 2]}}
    machine("m-inline", "M", M=inline_map("$.a", {"A": passing()}))
    run(5, "m-inline", **bad)
    machine("m-inline-noitems", "M", M=inline_map(None, {"A": passing()}))
    run(5, "m-inline-noitems", object={"k": 1}, array=[1, 2])
    caught("m-inline-all", inline_map("$.a", {"I": passing()}, start="I"))
    run(5, "m-inline-all", missing={"x": 1}, string={"a": "s"})
    machine("m-dist", "M", M=distributed_map("$.a", {"A": passing()}, Label="lbl"))
    run(5, "m-dist", **bad)
    machine("m-dist-noitems", "M", M=distributed_map(None, {"A": passing()}, Label="lbl"))
    run(5, "m-dist-noitems", object={"k": 1})


# $.k で振る舞いを変える子。ok はそのまま返し、fail は失敗し、wait は 25 秒待つ。
CHILD = {
    "C": {"Type": "Choice", "Default": "Ok",
          "Choices": [{"Variable": "$.k", "StringEquals": "fail", "Next": "Bad"},
                      {"Variable": "$.k", "StringEquals": "wait", "Next": "Slow"}]},
    "Ok": passing(),
    "Bad": {"Type": "Fail", "Error": "ChildError", "Cause": "child cause"},
    "Slow": {"Type": "Wait", "Seconds": 25, "End": True},
}


def items(*kinds):
    return {"items": [{"k": k} for k in kinds]}


def define_distributed():
    def dist(key, **fields):
        machine(key, "M", M=distributed_map("$.items", CHILD, start="C", Label="lbl", **fields))

    dist("d-default")
    run(6, "d-default", children=True, all_ok=items("ok", "ok"), one_fails=items("ok", "fail"),
        all_fail=items("fail", "fail"), single_fails=items("fail"))
    dist("d-count1", ToleratedFailureCount=1)
    run(6, "d-count1", children=True, one_fails=items("ok", "fail"), two_fail=items("fail", "fail"))
    dist("d-percent50", ToleratedFailurePercentage=50)
    run(6, "d-percent50", children=True, half_fails=items("ok", "fail"), all_fail=items("fail", "fail"))
    dist("d-express", child="EXPRESS")
    run(6, "d-express", children=True, one_fails=items("ok", "fail"))
    machine("d-catch", "M",
            M={**{k: v for k, v in distributed_map("$.items", CHILD, start="C", Label="lbl").items() if k != "End"},
               "Next": "Done",
               "Catch": [{"ErrorEquals": ["States.ALL"], "ResultPath": "$.caught", "Next": "Done"}]},
            Done=passing())
    run(6, "d-catch", children=True, one_fails=items("ok", "fail"))
    # 対照: Inline では子の失敗がそのまま親の失敗になるか。
    machine("d-inline", "M", M=inline_map("$.items", CHILD, start="C"))
    run(6, "d-inline", one_fails=items("ok", "fail"))

    run(7, "d-default", children=True, fail_and_wait=items("fail", "wait", "wait", "wait"))
    dist("d-serial", MaxConcurrency=1)
    run(7, "d-serial", children=True, fail_first=items("fail", "ok", "ok"))
    run(7, "d-express", children=True, fail_and_wait=items("fail", "wait", "wait"))
    run(7, "d-inline", fail_and_wait=items("fail", "wait"))


def define_context():
    selector = {"selector_ctx.$": "$$", "value.$": "$$.Map.Item.Value"}
    whole = {"A": passing(Parameters={"input.$": "$", "child_ctx.$": "$$"})}
    index = {"A": passing(Parameters={"i.$": "$$.Map.Item.Index"})}
    given = {"items": ["a", "b"]}
    machine("x-dist", "M", M=distributed_map("$.items", whole, ItemSelector=selector, Label="lbl"))
    machine("x-dist-nolabel", "M", M=distributed_map("$.items", whole))
    machine("x-dist-express", "M", M=distributed_map("$.items", whole, child="EXPRESS", Label="lbl"))
    machine("x-dist-index", "M", M=distributed_map("$.items", index, Label="lbl"))
    machine("x-inline", "M", M=inline_map("$.items", whole, ItemSelector=selector))
    machine("x-inline-index", "M", M=inline_map("$.items", index))
    for key in ["x-dist", "x-dist-nolabel", "x-dist-express", "x-dist-index"]:
        run(8, key, children=True, two=given)
    for key in ["x-inline", "x-inline-index"]:
        run(8, key, two=given)


def define_fail():
    values = {"ok": {"v": "text"}, "missing": {"x": 1}, "null": {"v": None}, "number": {"v": 1}, "bool": {"v": True},
              "object": {"v": {"k": 1}}, "array": {"v": ["t"]}, "empty_string": {"v": ""}}
    machine("e-cause", "A", A={"Type": "Fail", "Error": "E", "CausePath": "$.v"})
    run(9, "e-cause", **values)
    machine("e-error", "A", A={"Type": "Fail", "ErrorPath": "$.v", "Cause": "C"})
    run(9, "e-error", **values)
    machine("e-both", "A", A={"Type": "Fail", "ErrorPath": "$.e", "CausePath": "$.c"})
    run(9, "e-both", both_missing={"x": 1}, both_number={"e": 1, "c": 2})
    caught("e-cause-all", {"Type": "Fail", "Error": "E", "CausePath": "$.v"})
    run(9, "e-cause-all", ok={"v": "text"}, missing={"x": 1}, number={"v": 1})
    caught("e-none-all", {"Type": "Fail"})
    run(9, "e-none-all", run={"x": 1})
    machine("e-format", "A", A={"Type": "Fail", "Error": "E", "CausePath": "States.Format('x{}', $.v)"})
    run(9, "e-format", ok={"v": "text"}, missing={"x": 1})
    machine("e-json", "A", A={"Type": "Fail", "Error": "E", "CausePath": "States.JsonToString($.v)"})
    run(9, "e-json", object={"v": {"k": 1}}, missing={"x": 1})


def define_json():
    machine("j", "A", A=passing(Parameters={"s.$": "States.JsonToString($.v)", "v.$": "$.v"}))
    run(10, "j",
        key_order='{"v": {"b": 1, "a": 2, "10": 3, "9": 4, "B": 5, "\\u3042": 6}}',
        nested='{"v": {"z": [1, {"y": [ ], "x": { }}, null, true, false], "a": {"d": 1, "c": 2}}}',
        numbers='{"v": [1, 1.0, 1.10, 0.1, -0, -0.0, 12345678901]}',
        numbers_exponent='{"v": [1e3, 1E+3, 1.5e-7, 1e-7, 1e21, 1e25]}',
        numbers_big='{"v": [9007199254740993, 100000000000000000000, 1.234567890123456789]}',
        non_ascii='{"v": "\\u3042\\u00e9\\ud83d\\ude00\\u2028\\u2029\\u00a0\\u007f\\u0080\\ufeff"}',
        escapes='{"v": "q\\" bs\\\\ sl/ nl\\n cr\\r tab\\t bs\\b ff\\f one\\u0001 esc\\u001b"}',
        nul='{"v": "a\\u0000b"}',
        html='{"v": "<a href=\'x\'>&amp;</a> = + `"}',
        key_escapes='{"v": {"a\\"b": 1, "\\u00e9\\n": 2}}',
        string='{"v": "s"}', number='{"v": 1}', bool='{"v": true}', null='{"v": null}',
        empty_object='{"v": {}}', empty_array='{"v": []}', empty_string='{"v": ""}', missing='{"x": 1}')


def define_all():
    for define in [define_paths, define_choice, define_choice_paths, define_choice_rejected, define_wait, define_map,
                   define_distributed, define_context, define_fail, define_json]:
        define()


# ---------------------------------------------------------------- AWS の呼び出し

class AwsError(Exception):
    pass


slots = threading.Semaphore(PARALLEL)
call_count = 0
count_lock = threading.Lock()
stopping = threading.Event()
cleaning = threading.Event()
credentials = {}


def aws(service, operation, **params):
    """aws CLI を 1 回呼ぶ（STS・IAM と認証情報の取り出し）。失敗したら stderr の文言を持つ AwsError。"""
    command = ["aws", service, operation, "--output", "json", "--no-cli-pager"]
    if params:
        command += ["--cli-input-json", json.dumps(params)]
    done = subprocess.run(command, capture_output=True, encoding="utf-8", timeout=90)
    if done.returncode != 0:
        raise AwsError(done.stderr.strip())
    return json.loads(done.stdout) if done.stdout.strip() else {}


def load_credentials():
    done = subprocess.run(["aws", "configure", "export-credentials", "--format", "process"],
                          capture_output=True, encoding="utf-8", timeout=90)
    if done.returncode != 0:
        raise AwsError(done.stderr.strip())
    credentials.update(json.loads(done.stdout))


def signed_headers(host, region, target, body, now):
    """SigV4。認証情報はメモリの中だけに置き、どこにも書き出さない。"""
    stamp, day = now.strftime("%Y%m%dT%H%M%SZ"), now.strftime("%Y%m%d")
    headers = {"content-type": "application/x-amz-json-1.0", "host": host, "x-amz-date": stamp, "x-amz-target": target}
    if credentials.get("SessionToken"):
        headers["x-amz-security-token"] = credentials["SessionToken"]
    names = ";".join(sorted(headers))
    canonical = "\n".join(["POST", "/", "", *(f"{name}:{headers[name]}" for name in sorted(headers)), "", names,
                           hashlib.sha256(body).hexdigest()])
    scope = f"{day}/{region}/states/aws4_request"
    to_sign = "\n".join(["AWS4-HMAC-SHA256", stamp, scope, hashlib.sha256(canonical.encode()).hexdigest()])
    key = ("AWS4" + credentials["SecretAccessKey"]).encode()
    for part in [day, region, "states", "aws4_request"]:
        key = hmac.new(key, part.encode(), hashlib.sha256).digest()
    signature = hmac.new(key, to_sign.encode(), hashlib.sha256).hexdigest()
    headers["authorization"] = (f"AWS4-HMAC-SHA256 Credential={credentials['AccessKeyId']}/{scope}, "
                                f"SignedHeaders={names}, Signature={signature}")
    return headers


def sfn(operation, **params):
    """Step Functions を 1 回呼ぶ。スロットリング・5xx・接続の失敗だけ、間隔を空けてやり直す。

    CLI を使わないのは、呼び出しが 700 回を超え、CLI の起動だけで 1 分を超えるため。
    """
    global call_count
    region = os.environ["AWS_REGION"]
    suffix = "amazonaws.com.cn" if region.startswith("cn-") else "amazonaws.com"
    url = os.environ.get("MEASURE_ENDPOINT") or f"https://states.{region}.{suffix}"
    body = json.dumps(params).encode()
    for attempt in range(1, ATTEMPTS + 1):
        try:
            with slots:
                if stopping.is_set():
                    raise AwsError("中断した")
                with count_lock:
                    call_count += 1
                headers = signed_headers(url.split("//")[1], region, f"AWSStepFunctions.{operation}", body,
                                         datetime.datetime.now(datetime.timezone.utc))
                request = urllib.request.Request(url + "/", data=body, headers=headers, method="POST")
                with urllib.request.urlopen(request, timeout=30) as response:
                    return json.loads(response.read() or b"{}")
        except urllib.error.HTTPError as error:
            text = error.read().decode("utf-8", "replace")
            # DoesNotExist は、作成・開始の直後にまだ見えていないだけのことがある（結果整合）。
            retryable = error.code >= 500 or any(
                word in text for word in ["Throttling", "TooManyRequests", "DoesNotExist"]) and not cleaning.is_set()
            failure = AwsError(f"{error.code} {text}")
        except (urllib.error.URLError, TimeoutError, ConnectionError, http.client.HTTPException) as error:
            retryable, failure = True, AwsError(f"接続の失敗: {error}")
        if not retryable or attempt == ATTEMPTS:
            raise failure
        time.sleep(min(0.5 * 2 ** attempt, 8) * random.uniform(0.5, 1))


class Session:
    """1 回の測定。run_dir/resources.json に、作る前の時点で名前を書いておく（後始末の頼り）。"""

    def __init__(self, run_dir, plan):
        self.dir = run_dir
        self.plan = plan
        self.partition = plan["partition"]
        self.where = f"{plan['region']}:{plan['account']}"

    def machine_arn(self, key):
        return f"arn:{self.partition}:states:{self.where}:stateMachine:{self.plan['name']}-{key}"

    def save(self, name, value):
        path = self.dir / "raw" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(value, ensure_ascii=False, indent=1), encoding="utf-8")

    # ---- 作る

    def create_role(self):
        trust = {"Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Principal": {"Service": "states.amazonaws.com"}, "Action": "sts:AssumeRole"}]}
        base = f"arn:{self.partition}:states:{self.where}"
        policy = {"Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": ["states:StartExecution"],
             "Resource": f"{base}:stateMachine:{self.plan['name']}-*"},
            {"Effect": "Allow", "Action": ["states:DescribeExecution", "states:StopExecution"],
             "Resource": [f"{base}:execution:{self.plan['name']}-*", f"{base}:express:{self.plan['name']}-*"]}]}
        name = self.plan["role_name"]
        role = aws("iam", "create-role", RoleName=name, AssumeRolePolicyDocument=json.dumps(trust))
        aws("iam", "put-role-policy", RoleName=name, PolicyName="measure", PolicyDocument=json.dumps(policy))
        return role["Role"]["Arn"]

    def create_machine(self, key, role_arn, patience=0):
        """作れれば None、定義が弾かれたらその文言。ロールが行き渡っていないだけなら patience 秒まで待つ。"""
        until = time.monotonic() + patience
        while True:
            try:
                sfn("CreateStateMachine", name=f"{self.plan['name']}-{key}", type="STANDARD", roleArn=role_arn,
                    definition=json.dumps(machines[key]))
                return None
            except AwsError as error:
                if "InvalidDefinition" in str(error):
                    return str(error)
                if time.monotonic() > until or stopping.is_set():
                    raise
                time.sleep(2)

    def wait_for_role(self, role_arn):
        """ロールが行き渡るまで、Distributed の Map（子の実行を始める許可が要る）を流し続ける。"""
        refused = self.create_machine("m-dist", role_arn, patience=60)
        if refused:
            raise AwsError(f"確認用の定義 m-dist が弾かれた: {refused}")
        until = time.monotonic() + 60
        while True:
            state = self.execute("m-dist", '{"a": [1]}', DEADLINE)
            if state["status"] == "SUCCEEDED":
                return
            if time.monotonic() > until:
                raise AwsError(f"ロールの準備ができない: {state.get('error')}: {state.get('cause')}")
            time.sleep(2)

    # ---- 流す

    def execute(self, key, text, deadline):
        arn = sfn("StartExecution", stateMachineArn=self.machine_arn(key), input=text)["executionArn"]
        began, interval = time.monotonic(), 1
        while True:
            state = sfn("DescribeExecution", executionArn=arn)
            if state["status"] in TERMINAL:
                return state
            if time.monotonic() - began > deadline:
                sfn("StopExecution", executionArn=arn, error="MeasureDeadline")
                state["status"] = f"RUNNING（{deadline} 秒待っても終わらないので止めた）"
                return state
            time.sleep(interval)
            interval = min(interval + 1, 4)  # DescribeExecution の枠（少ないリージョンで毎秒 10）を使い切らない

    def measure(self, case):
        """1 件を流して、結果を辞書で返す。失敗は「未測定」として残し、ほかの件を止めない。"""
        result = {"item": case["item"], "id": case["id"], "input": case["input"]}
        try:
            for attempt in range(1, 4):
                state = self.execute(case["machine"], case["input"], case["deadline"])
                result.update(attempts=attempt, status=state["status"], error=state.get("error"),
                              cause=state.get("cause"), output=state.get("output"),
                              start=state.get("startDate"), stop=state.get("stopDate"))
                text = f"{state.get('error')} {state.get('cause')}"
                if not any(word in text for word in ["not authorized", "AccessDenied", "assume the role"]):
                    break
                time.sleep(5)
            if case["children"]:
                result["map_runs"] = self.children(state["executionArn"])
            # 成功した実行の履歴は、待った時間を見る 4 だけで要る（呼び出しの数を抑える）。
            history = {"events": []}
            if state["status"] != "SUCCEEDED" or case["item"] == 4:
                history = sfn("GetExecutionHistory", executionArn=state["executionArn"])
            result["events"] = [[e["timestamp"], e["type"]] for e in history["events"]]
            self.save(case["id"] + ".json", {"case": case, "execution": state, "history": history,
                                             "map_runs": result.get("map_runs")})
        except Exception as error:  # 1 件の失敗でほかを止めない
            result["unmeasured"] = f"{type(error).__name__}: {error}"
        return result

    def children(self, execution_arn):
        """Map Run ごとの、終わったあとの件数と子の実行。子が終わるまで（最長 35 秒）待つ。"""
        found = []
        refs = sfn("ListMapRuns", executionArn=execution_arn)["mapRuns"]
        for ref in refs:
            until = time.monotonic() + 35
            while True:
                map_run = sfn("DescribeMapRun", mapRunArn=ref["mapRunArn"])
                try:
                    listed = sfn("ListExecutions", mapRunArn=ref["mapRunArn"])["executions"]
                except AwsError as error:  # EXPRESS の子は一覧できない見込み
                    listed, map_run["list_error"] = [], str(error)
                # 一覧は結果整合なので、終わった子の数が Map Run の件数に届くまで待つ。
                counts = map_run.get("executionCounts", {})
                complete = "list_error" in map_run or len(listed) >= counts.get("total", 0)
                if map_run["status"] in TERMINAL and complete and all(e["status"] in TERMINAL for e in listed):
                    break
                if time.monotonic() > until:
                    map_run["list_error"] = f"35 秒待っても揃わない（一覧 {len(listed)} 件）"
                    break
                time.sleep(3)
            described = [sfn("DescribeExecution", executionArn=e["executionArn"]) for e in listed]
            found.append({"map_run": map_run, "children": described})
        if not refs:
            raise AwsError("Map Run が見つからない")
        return found

    # ---- 消す

    def cleanup(self, interrupted):
        """作ったものを名前で消す。残ったものを返す。途中で止まったときは、流れている実行も止める。"""
        stopping.clear()  # ここから先の呼び出しは通す
        cleaning.set()

        def drop(key):
            arn = self.machine_arn(key)
            try:
                running = sfn("ListExecutions", stateMachineArn=arn, statusFilter="RUNNING") if interrupted else {}
                for execution in running.get("executions", []):
                    sfn("StopExecution", executionArn=execution["executionArn"])
            except AwsError as error:
                if "StateMachineDoesNotExist" in str(error):
                    return None
                print(f"  実行を止められない: {key}: {error}", file=sys.stderr)
            try:
                sfn("DeleteStateMachine", stateMachineArn=arn)
                return None
            except AwsError as error:
                return f"{arn}: {error}"

        with ThreadPoolExecutor(PARALLEL) as pool:
            left = [message for message in pool.map(drop, self.plan["machines"]) if message]
        if self.plan["role_name"]:
            for operation, extra in [("delete-role-policy", {"PolicyName": "measure"}), ("delete-role", {})]:
                try:
                    aws("iam", operation, RoleName=self.plan["role_name"], **extra)
                except AwsError as error:
                    if "NoSuchEntity" not in str(error):
                        left.append(f"role {self.plan['role_name']}: {operation}: {error}")
        return left


# ---------------------------------------------------------------- まとめ

def seconds_between(begin, end):
    return round(end - begin, 3)


def summarize(session, results, refused, took, left):
    lines = [
        "# issue #2 の実測の要約",
        "",
        f"- 日時: {datetime.datetime.now().astimezone().isoformat(timespec='seconds')} / 所要 {took:.0f} 秒",
        f"- Step Functions の呼び出し {call_count} 回（ほかに STS 1 回、IAM 4 回）、作ったステートマシン {len(machines) - len(refused)} 個、実行 {len(results)} 件",
        f"- 後始末: {'残りなし' if not left else '残りあり（下の一覧）'}",
        f"- 未測定: {sum('unmeasured' in r for r in results)} 件",
        "- 値は測ったアカウントでの結果。アカウント ID とリージョンは伏せてある。",
    ]
    lines += [f"  - 残り: {message}" for message in left]
    for item, title in ITEMS.items():
        lines += ["", f"## {item}. {title}", ""]
        for key in [k for k in refused if any(c["machine"] == k and c["item"] == item for c in runs)]:
            lines += [f"### {key} — 作成で弾かれた", "", f"- 定義: `{json.dumps(machines[key], ensure_ascii=False)}`",
                      f"- 応答: `{refused[key]}`", ""]
        shown = None
        for result in [r for r in results if r["item"] == item]:
            key = result["id"].split("/")[0]
            if key != shown:
                shown = key
                lines += [f"### {key}", "", f"定義: `{json.dumps(machines[key]['States'], ensure_ascii=False)}`", ""]
            lines += describe(result)
    text = "\n".join(lines) + "\n"
    # 権限不足の文言に出る、呼び出した人の名前（SSO ではメールアドレス）。
    text = text.replace(session.plan["caller"], "<caller>")
    if os.environ.get("ROLE_ARN"):
        text = text.replace(os.environ["ROLE_ARN"], "<role>")
    return text.replace(session.plan["account"], MASKED_ACCOUNT).replace(session.plan["region"], "<region>")


def describe(result):
    lines = [f"- **{result['id']}** 入力 `{result['input']}`"]
    if "unmeasured" in result:
        lines.append(f"  - 未測定: {result['unmeasured']}")
        if "status" not in result:
            return lines
    lines.append(f"  - {result['status']}（{seconds_between(result['start'], result['stop']) if result['stop'] else '-'} 秒）")
    # cause・output は JSON の文字列として出す（前後の空白・改行・制御文字が見えるように）。
    for field in ["error", "cause", "output"]:
        if result.get(field) is not None:
            lines.append(f"  - {field}: `{json.dumps(result[field], ensure_ascii=result['item'] == 10)}`")
    if "events" in result and result["status"] != "SUCCEEDED":
        lines.append(f"  - 履歴: {' → '.join(name for _, name in result['events'])}")
    for found in result.get("map_runs", []):
        map_run = found["map_run"]
        counts = {k: v for k, v in map_run["itemCounts"].items() if v}
        lines.append(f"  - Map Run: {map_run['status']} itemCounts={json.dumps(counts)}"
                     f" stop=+{offset(result, map_run.get('stopDate'))} 親の stop=+{offset(result, result['stop'])}"
                     f" arn=`{map_run['mapRunArn']}`" + (f" 一覧: {map_run['list_error']}" if "list_error" in map_run else ""))
        for child in found["children"]:
            fields = {k: child.get(k) for k in ["name", "status", "error", "cause", "input", "output"] if child.get(k) is not None}
            lines.append(f"    - 子 start=+{offset(result, child['startDate'])} stop=+{offset(result, child.get('stopDate'))}"
                         f" arn=`{child['executionArn']}` `{json.dumps(fields, ensure_ascii=False)}`")
    return lines


def offset(result, moment):
    return f"{seconds_between(result['start'], moment)}s" if moment else "-"


# ---------------------------------------------------------------- 入口

def preflight():
    """疎通を見て、アカウント・リージョン・パーティションを返す。ここまでは読み取りだけ。"""
    identity = aws("sts", "get-caller-identity")
    region = os.environ.get("AWS_REGION") or os.environ.get("AWS_DEFAULT_REGION")
    if not region:
        found = subprocess.run(["aws", "configure", "get", "region"], capture_output=True, encoding="utf-8")
        region = found.stdout.strip()
    if not region:
        raise AwsError("リージョンが決まらない。AWS_REGION を渡す")
    os.environ["AWS_REGION"] = region
    load_credentials()
    sfn("ListStateMachines", maxResults=1)
    return identity["Account"], region, identity["Arn"].split(":")[1], identity["Arn"].split(":", 5)[5]


def measure_all():
    began = time.monotonic()
    account, region, partition, caller = preflight()
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    run_dir = Path.home() / "sfn-local-measurements" / "issue-2" / f"run-{stamp}"
    run_dir.mkdir(parents=True)
    given_role = os.environ.get("ROLE_ARN")
    name = f"{PREFIX}{stamp}"
    plan = {"account": account, "region": region, "partition": partition, "caller": caller, "name": name,
            "machines": list(machines), "role_name": None if given_role else name}
    (run_dir / "resources.json").write_text(json.dumps(plan, indent=1), encoding="utf-8")
    print(f"出力先: {run_dir}\nステートマシン {len(machines)} 個・実行 {len(runs)} 件を流す（約 1 分）\n"
          f"強制終了などで残ったときに消す: python3 {sys.argv[0]} cleanup {run_dir}", flush=True)

    session = Session(run_dir, plan)
    results, refused, left, finished = [], {}, [], False
    try:
        role_arn = given_role or session.create_role()
        session.wait_for_role(role_arn)
        print(f"ロールの準備ができた（{time.monotonic() - began:.0f} 秒）", flush=True)
        with ThreadPoolExecutor(max_workers=len(runs)) as pool:
            try:
                created = {key: pool.submit(session.create_machine, key, role_arn, 20)
                           for key in machines if key != "m-dist"}
                # 子を待つ件は長いので、先に始める。
                cases = {case["id"]: pool.submit(run_when_created, session, case, created.get(case["machine"]))
                         for case in sorted(runs, key=lambda case: not case["children"])}
                for case in runs:
                    outcome = cases[case["id"]].result()
                    if "refused" in outcome:
                        refused[case["machine"]] = outcome["refused"]
                    else:
                        results.append(outcome)
                finished = True
            except BaseException:
                stopping.set()
                pool.shutdown(wait=True, cancel_futures=True)
                raise
    finally:
        for number in [signal.SIGINT, signal.SIGTERM, signal.SIGHUP]:
            signal.signal(number, signal.SIG_IGN)
        print("後始末をする（10 秒ほど。Ctrl-C は効かない）", flush=True)
        left = session.cleanup(interrupted=not finished)
        for message in left:
            print(f"残っている: {message}", file=sys.stderr)
        (run_dir / "results.json").write_text(
            json.dumps({"results": results, "refused": refused}, ensure_ascii=False, indent=1), encoding="utf-8")
        text = summarize(session, results, refused, time.monotonic() - began, left)
        (run_dir / "summary.md").write_text(text, encoding="utf-8")
        print(f"要約: {run_dir / 'summary.md'}（{time.monotonic() - began:.0f} 秒、呼び出し {call_count} 回）", flush=True)
    return 1 if left or any("unmeasured" in r for r in results) else 0


def run_when_created(session, case, creation):
    try:
        message = creation.result() if creation else None
    except Exception as error:  # 定義のせいではない作成の失敗
        return {"item": case["item"], "id": case["id"], "input": case["input"], "unmeasured": f"作れない: {error}"}
    return {"refused": message} if message else session.measure(case)


def main():
    define_all()
    command = sys.argv[1:]
    if command == ["plan"]:
        for case in runs:
            print(case["item"], case["id"], case["input"], sep="\t")
        print(f"ステートマシン {len(machines)} 個・実行 {len(runs)} 件")
        return 0
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    signal.signal(signal.SIGHUP, lambda *_: sys.exit(129))
    if len(command) == 2 and command[0] == "cleanup":
        run_dir = Path(command[1])
        plan = json.loads((run_dir / "resources.json").read_text(encoding="utf-8"))
        os.environ["AWS_REGION"] = plan["region"]
        load_credentials()
        left = Session(run_dir, plan).cleanup(interrupted=True)
        print("\n".join(left) or "残りなし")
        return 1 if left else 0
    if command:
        print(__doc__, file=sys.stderr)
        return 2
    try:
        return measure_all()
    except AwsError as error:
        print(f"止まった: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
