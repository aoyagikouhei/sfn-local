#!/usr/bin/env python3
"""issue #30: 履歴・一覧・停止の応答と、残りの未実測を本物の Step Functions で測る。

使い方:
  AWS_PROFILE=<プロファイル> AWS_REGION=<リージョン> python3 tools/measure/issue-30.py
  python3 tools/measure/issue-30.py plan                # AWS を呼ばずに、作るものと流すものの一覧を出す
  python3 tools/measure/issue-30.py cleanup <run-dir>   # 途中で落ちて残ったものを消す

- 要るもの: python3（標準ライブラリだけ）、aws CLI v2。呼び出しと後始末の部品は、隣の issue-2.py を読み込んで使う。
- 作るもの: 名前が sfnlocal-measure-<日時> で始まるステートマシン（1 つだけ EXPRESS）、Lambda 関数 1 つ、IAM ロール 1 つ
  （Step Functions と Lambda で兼ねる。ログの許可は付けないので、ロググループはできない）。最後に全部消す。
- 後始末で「実行を止められない: express: …」と 1 行出るのは想定どおり（EXPRESS は実行の一覧を取れない）。消すのは続く。
- Lambda を作れないときは、Lambda の要る件だけ「飛ばした」と記録して残りを測る。
- ロールを作れない環境では、同じ許可を持つロールを ROLE_ARN で渡す（そのロールは消さない）。
- 出力: $HOME/sfn-local-measurements/issue-30/run-<日時>/。summary.md はアカウント ID・リージョン・呼び出した人の名前を
  伏せてある。results.json は伏せていない。
"""

import base64
import datetime
import http.client
import importlib.util
import io
import json
import os
import random
import signal
import sys
import threading
import time
import urllib.error
import urllib.request
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("issue_2", Path(__file__).with_name("issue-2.py"))
base = importlib.util.module_from_spec(spec)
spec.loader.exec_module(base)
AwsError, aws, machine, passing, machines = base.AwsError, base.aws, base.machine, base.passing, base.machines

ITEMS = {
    1: "履歴のイベントの並びと詳細",
    2: "GetExecutionHistory の引数とエラー",
    3: "ListExecutions の並び・絞り込み・ページ送り・エラー",
    4: "StopExecution の応答と、止めた後の見え方",
    5: "フィルタの型の違う比較",
    6: "Wait の `$$` と、秒数の指定の誤り",
}
EXPRESS = {"express"}
LAMBDA_AT_ONCE = 5  # 同時実行の枠が 10 しか無いアカウントで、絞られた失敗を混ぜないため
NOT_READY = ["not authorized", "AccessDenied", "assume the role", "cannot be assumed", "TooManyRequestsException"]

FUNCTION = '''
import time

class ChildError(Exception):
    pass

def handler(event, context):
    mode = event.get("mode")
    if mode == "sleep":
        time.sleep(event["seconds"])
    if mode == "fail" or (mode == "fail_once" and event["retry"] == 0):
        raise ChildError("boom")
    return {"b": 1, "a": event}
'''

cases = []  # {item, id, needs_lambda, work(session) -> 記録}
lambda_slots = threading.Semaphore(LAMBDA_AT_ONCE)
FUNCTION_ARN = "<<function-arn>>"  # 定義の中の仮の値。作るときに本物の ARN に置き換える


# ---------------------------------------------------------------- 呼び出し

def call(operation, params, retry_missing=True):
    """1 回呼んで (状態コード, 本文) を返す。エラーの応答も測る対象なので、例外にしない。

    やり直すのは、スロットリング・5xx・接続の失敗と、retry_missing のときの DoesNotExist（作った直後の結果整合）だけ。
    """
    region = os.environ["AWS_REGION"]
    suffix = "amazonaws.com.cn" if region.startswith("cn-") else "amazonaws.com"
    url = os.environ.get("MEASURE_ENDPOINT") or f"https://states.{region}.{suffix}"
    body = json.dumps(params).encode()
    for attempt in range(1, base.ATTEMPTS + 1):
        try:
            with base.slots:
                if base.stopping.is_set():
                    raise AwsError("中断した")
                with base.count_lock:
                    base.call_count += 1
                headers = base.signed_headers(url.split("//")[1], region, f"AWSStepFunctions.{operation}", body,
                                              datetime.datetime.now(datetime.timezone.utc))
                request = urllib.request.Request(url + "/", data=body, headers=headers, method="POST")
                with urllib.request.urlopen(request, timeout=30) as response:
                    return response.status, json.loads(response.read() or b"{}")
        except urllib.error.HTTPError as error:
            text = error.read().decode("utf-8", "replace")
            words = ["Throttling", "TooManyRequests"] + (["DoesNotExist"] if retry_missing else [])
            retryable = error.code >= 500 or any(word in text for word in words)
            try:
                answer = error.code, json.loads(text)
            except ValueError:
                answer = error.code, {"text": text}
        except (urllib.error.URLError, TimeoutError, ConnectionError, http.client.HTTPException) as error:
            retryable, answer = True, (0, {"text": f"接続の失敗: {error}"})
        if not retryable or attempt == base.ATTEMPTS:
            return answer
        time.sleep(min(0.5 * 2 ** attempt, 8) * random.uniform(0.5, 1))


def must(operation, **params):
    status, body = call(operation, params)
    if status != 200:
        raise AwsError(f"{operation}: {status} {json.dumps(body, ensure_ascii=False)}")
    return body


def probe(record, title, operation, _missing=False, **params):
    """応答そのものを測る呼び出し。DoesNotExist も答えなので、やり直さない（_missing を渡したときを除く）。"""
    status, body = call(operation, params, retry_missing=_missing)
    record["probes"].append({"title": title, "operation": operation, "request": params, "status": status, "body": body})
    return body


def new_record():
    return {"probes": [], "executions": []}


# ---------------------------------------------------------------- 実行を流して記録する

def start(session, key, given=None, name=None):
    text = given if isinstance(given, str) else json.dumps({} if given is None else given)
    extra = {"name": name} if name else {}
    return must("StartExecution", stateMachineArn=session.machine_arn(key), input=text, **extra)["executionArn"]


def wait_for(arn, deadline=base.DEADLINE):
    began = time.monotonic()
    while True:
        state = must("DescribeExecution", executionArn=arn)
        if state["status"] in base.TERMINAL:
            return state
        if time.monotonic() - began > deadline:
            raise AwsError(f"{deadline} 秒待っても終わらない")
        time.sleep(1)


def history_of(arn):
    events, token = [], {}
    while True:
        page = must("GetExecutionHistory", executionArn=arn, maxResults=1000, **token)
        events += page["events"]
        if not page.get("nextToken"):
            return events
        token = {"nextToken": page["nextToken"]}


def observe(record, title, arn, children=False):
    """終わるのを待ち、DescribeExecution と履歴の全体（children なら Map Run の子の分も）を記録に足す。"""
    state = wait_for(arn)
    record["executions"].append({"title": title, "describe": state, "events": history_of(arn)})
    if not children:
        return state
    for ref in must("ListMapRuns", executionArn=arn)["mapRuns"]:
        until = time.monotonic() + 25
        while True:
            map_run = must("DescribeMapRun", mapRunArn=ref["mapRunArn"])
            listed = must("ListExecutions", mapRunArn=ref["mapRunArn"])["executions"]
            total = map_run.get("executionCounts", {}).get("total", 0)
            if map_run["status"] in base.TERMINAL and len(listed) >= total \
                    and all(e["status"] in base.TERMINAL for e in listed):
                break
            if time.monotonic() > until:
                record["note"] = f"Map Run の子が 25 秒で揃わない（一覧 {len(listed)} 件 / {total} 件）"
                break
            time.sleep(2)
        record["probes"].append({"title": f"{title}: Map Run", "operation": "DescribeMapRun", "request": {},
                                 "status": 200, "body": map_run})
        for child in listed:
            observe(record, f"{title}: 子 {child['name']}", child["executionArn"])
    return state


def case(item, name, work, needs_lambda=False):
    cases.append({"item": item, "id": name, "work": work, "needs_lambda": needs_lambda})


def flow(item, key, given=None, needs_lambda=False, children=False, label="run"):
    """定義を 1 回流して、結果と履歴を記録する件。"""
    def work(session):
        for _ in range(4):
            record = new_record()
            state = observe(record, "実行", start(session, key, given), children)
            # ロールの行き渡りの遅れで落ちたものは、測ったことにしない。
            if not any(word in json.dumps(record["executions"]) for word in NOT_READY):
                return record
            time.sleep(4)
        raise AwsError(f"許可か枠の失敗が続く: {state.get('error')}: {state.get('cause')}")
    case(item, f"{key}/{label}", work, needs_lambda)


# ---------------------------------------------------------------- 1. 履歴

def define_history():
    machine("basic", "A",
            A=dict(Type="Pass", Result={"k": 1}, ResultPath="$.r", Next="B"),
            B={"Type": "Choice", "Choices": [{"Variable": "$.go", "StringEquals": "wait", "Next": "C"}], "Default": "D"},
            C={"Type": "Wait", "Seconds": 1, "Next": "D"},
            D={"Type": "Succeed"})
    flow(1, "basic", '{"go": "wait"}', label="wait")
    flow(1, "basic", '{"go": "x"}', label="default")
    machine("pass-end", "A", A=passing())
    flow(1, "pass-end", '{"x": 1}')
    machine("fail", "A", A={"Type": "Fail", "Error": "E", "Cause": "C"})
    flow(1, "fail")
    machine("fail-bare", "A", A={"Type": "Fail"})
    flow(1, "fail-bare")
    machine("fail-path", "A", A={"Type": "Fail", "CausePath": "$.nothing"})
    flow(1, "fail-path")
    machine("choice-none", "A", A={"Type": "Choice", "Choices": [{"Variable": "$.x", "StringEquals": "a", "Next": "B"}]},
            B={"Type": "Succeed"})
    flow(1, "choice-none", {"x": "b"}, label="no_match")
    flow(1, "choice-none", {}, label="variable_missing")
    machine("pass-error", "A", A=passing(Parameters={"r.$": "$.nothing"}))
    flow(1, "pass-error")
    machine("input-error", "A", A=passing(InputPath="$.nothing"))
    flow(1, "input-error")
    # 2 つ目のステートで落ちるときの、前置きの event id
    machine("second-error", "A", A=dict(Type="Pass", Next="B"), B=passing(Parameters={"r.$": "$.nothing"}))
    flow(1, "second-error")
    machine("wait-error", "A", A={"Type": "Wait", "SecondsPath": "$.nothing", "End": True})
    flow(1, "wait-error")
    machine("timed-out", "A", A={"Type": "Wait", "Seconds": 20, "End": True})
    machines["timed-out"]["TimeoutSeconds"] = 1
    flow(1, "timed-out")
    define_tasks()
    define_maps()


def define_tasks():
    retry = [{"ErrorEquals": ["ChildError"], "IntervalSeconds": 1, "MaxAttempts": 1, "BackoffRate": 1}]
    catch = [{"ErrorEquals": ["States.ALL"], "ResultPath": "$.caught", "Next": "Caught"}]
    kinds = {
        "ok": ({"mode": "ok"}, {}),
        "fail": ({"mode": "fail"}, {}),
        "retry-ok": ({"mode": "fail_once", "retry.$": "$$.State.RetryCount"}, {"Retry": retry}),
        "retry-spent": ({"mode": "fail"}, {"Retry": retry}),
        "catch": ({"mode": "fail"}, {"Catch": catch}),
        "timeout": ({"mode": "sleep", "seconds": 5}, {"TimeoutSeconds": 1}),
        "timeout-catch": ({"mode": "sleep", "seconds": 5}, {"TimeoutSeconds": 1, "Catch": catch}),
        "bad-input": ({"mode.$": "$.nothing"}, {}),
        "missing": ({"mode": "ok"}, {}),
    }
    for kind, (payload, extra) in kinds.items():
        # 無い関数は、許可のある名前（作った関数の名前で始まるもの）にして、許可の失敗と分ける。
        name = FUNCTION_ARN + ("-missing" if kind == "missing" else "")
        tail = {"Caught": passing()} if "Catch" in extra else {}
        machine(f"sdk-{kind}", "A", A={"Type": "Task", "Resource": "arn:aws:states:::lambda:invoke", **extra,
                                       "Parameters": {"FunctionName": name, "Payload": payload}, "End": True}, **tail)
        machine(f"arn-{kind}", "A", A={"Type": "Task", "Resource": name, **extra, "Parameters": payload, "End": True}, **tail)
        flow(1, f"sdk-{kind}", {"x": 1}, needs_lambda=True)
        flow(1, f"arn-{kind}", {"x": 1}, needs_lambda=True)
    machine("sdk-exec-timeout", "A", A={"Type": "Task", "Resource": "arn:aws:states:::lambda:invoke", "End": True,
            "Parameters": {"FunctionName": FUNCTION_ARN, "Payload": {"mode": "sleep", "seconds": 5}}})
    machines["sdk-exec-timeout"]["TimeoutSeconds"] = 2
    flow(1, "sdk-exec-timeout", needs_lambda=True)


def map_state(mode, child, **fields):
    config = {"Mode": mode, **({"ExecutionType": "STANDARD"} if mode == "DISTRIBUTED" else {})}
    return {"Type": "Map", "ItemsPath": "$.items", "End": True, **fields,
            "ItemProcessor": {"ProcessorConfig": config, "StartAt": "C", "States": child}}


def define_maps():
    good = {"C": passing()}
    bad = {"C": {"Type": "Choice", "Choices": [{"Variable": "$", "StringEquals": "bad", "Next": "F"}], "Default": "S"},
           "F": {"Type": "Fail", "Error": "ChildError", "Cause": "child cause"}, "S": {"Type": "Succeed"}}
    catch = [{"ErrorEquals": ["States.ALL"], "ResultPath": "$.caught", "Next": "Caught"}]
    for short, mode in [("inline", "INLINE"), ("dist", "DISTRIBUTED")]:
        children = mode == "DISTRIBUTED"
        machine(f"{short}-ok", "M", M=map_state(mode, good, MaxConcurrency=1))
        flow(1, f"{short}-ok", {"items": ["a", "b"]}, children=children, label="two")
        flow(1, f"{short}-ok", {"items": []}, children=children, label="empty")
        flow(1, f"{short}-ok", {"items": 1}, label="not_array")
        flow(1, f"{short}-ok", {}, label="missing")
        machine(f"{short}-fail", "M", M=map_state(mode, bad, MaxConcurrency=1))
        flow(1, f"{short}-fail", {"items": ["ok", "bad", "ok"]}, children=children)
        machine(f"{short}-catch", "M", M={k: v for k, v in map_state(mode, bad, MaxConcurrency=1, Catch=catch).items()},
                Caught=passing())
        flow(1, f"{short}-catch", {"items": ["bad"]}, label="child_fails")
        flow(1, f"{short}-catch", {}, label="items_missing")
    machine("inline-parallel", "M", M=map_state("INLINE", good))
    flow(1, "inline-parallel", {"items": ["a", "b", "c"]})


# ---------------------------------------------------------------- 2. GetExecutionHistory

def missing_execution(session, key="basic"):
    return session.machine_arn(key).replace(":stateMachine:", ":execution:") + ":no-such-execution"


def bad_arns(session):
    """ARN の形の誤り。操作によらず同じ並びで試す。"""
    execution = missing_execution(session)
    return {
        "空文字列": "", "ARN でない": "abc", "名前の無い実行": execution.rsplit(":", 1)[0],
        "別のサービス": execution.replace(":states:", ":lambda:"), "別のリージョン": execution.replace(session.plan["region"], "xx-test-1"),
        "別のアカウント": execution.replace(session.plan["account"], "000000000000"),
        "名前に使えない文字": execution + "*", "長すぎる名前": execution + "x" * 300,
    }


def probe_history(session):
    record = new_record()
    ask = lambda title, **params: probe(record, title, "GetExecutionHistory", **params)
    arn = start(session, "basic", '{"go": "wait"}')
    other = start(session, "fail")
    express = start(session, "express")
    running = start(session, "waiting")
    ask("走っている実行", executionArn=running, _missing=True)
    must("StopExecution", executionArn=running)
    wait_for(arn), wait_for(other)
    ask("既定", executionArn=arn)
    ask("reverseOrder: true", executionArn=arn, reverseOrder=True)
    ask("includeExecutionData: false", executionArn=arn, includeExecutionData=False)
    ask("includeExecutionData: false（Fail）", executionArn=other, includeExecutionData=False)
    for reverse in [False, True]:
        token, page = {}, 1
        while page < 10:
            answer = ask(f"maxResults: 3 の {page} ページ目（reverseOrder: {reverse}）", executionArn=arn, maxResults=3,
                         reverseOrder=reverse, **token)
            if page == 1 and not reverse:
                first = answer.get("nextToken")
            if not answer.get("nextToken"):
                break
            token, page = {"nextToken": answer["nextToken"]}, page + 1
    total = len(history_of(arn))
    ask("maxResults がちょうど件数", executionArn=arn, maxResults=total)
    if first:
        ask("続きを maxResults: 1 で", executionArn=arn, nextToken=first, maxResults=1)
        ask("続きを maxResults 無しで", executionArn=arn, nextToken=first)
        ask("続きを逆順で", executionArn=arn, nextToken=first, reverseOrder=True, maxResults=3)
        ask("続きを includeExecutionData: false で", executionArn=arn, nextToken=first, includeExecutionData=False)
        ask("別の実行の nextToken", executionArn=other, nextToken=first)
    for value in [0, -1, 1000, 1001, "1", 1.5]:
        ask(f"maxResults: {value!r}", executionArn=arn, maxResults=value)
    for value in ["", "abc", 1]:
        ask(f"nextToken: {value!r}", executionArn=arn, nextToken=value)
    ask("reverseOrder が文字列", executionArn=arn, reverseOrder="true")
    ask("無い実行", executionArn=missing_execution(session))
    ask("無いステートマシンの実行", executionArn=missing_execution(session, "no-such-machine"))
    ask("ステートマシンの ARN", executionArn=session.machine_arn("basic"))
    ask("executionArn が無い")
    ask("EXPRESS の実行", executionArn=express)
    for title, bad in bad_arns(session).items():
        ask(title, executionArn=bad)
    gone = missing_execution(session)
    ask("順: 無い実行 と maxResults: 1001", executionArn=gone, maxResults=1001)
    ask("順: 無い実行 と 不正な nextToken", executionArn=gone, nextToken="abc")
    ask("順: 不正な ARN と maxResults: 1001", executionArn="abc", maxResults=1001)
    ask("順: 不正な ARN と 不正な nextToken", executionArn="abc", nextToken="abc")
    ask("順: maxResults: 1001 と 不正な nextToken", executionArn=arn, maxResults=1001, nextToken="abc")
    return record


def probe_history_lambda(session):
    record = new_record()
    for key in ["sdk-ok", "sdk-fail", "arn-ok", "arn-fail"]:
        arn = start(session, key, {"x": 1})
        wait_for(arn)
        probe(record, f"includeExecutionData: false（{key}）", "GetExecutionHistory", executionArn=arn,
              includeExecutionData=False)
    return record


def define_probes():
    machine("express", "A", A=passing())
    machine("waiting", "A", A={"Type": "Wait", "Seconds": 60, "End": True})
    machine("listed", "A", A={"Type": "Choice", "Default": "W", "Choices": [
        {"Variable": "$.go", "StringEquals": "ok", "Next": "S"}, {"Variable": "$.go", "StringEquals": "fail", "Next": "F"}]},
            W={"Type": "Wait", "Seconds": 60, "End": True}, S={"Type": "Succeed"}, F={"Type": "Fail"})
    machine("never-run", "A", A=passing())
    case(2, "history", probe_history)
    case(2, "history-lambda", probe_history_lambda, needs_lambda=True)
    case(3, "list", probe_list)
    case(4, "stop", probe_stop)
    case(4, "stop-names", probe_stop_names)
    machine("stop-inline", "M", M=map_state("INLINE", {"C": {"Type": "Wait", "Seconds": 60, "End": True}}))
    machine("stop-dist", "M", M=map_state("DISTRIBUTED", {"C": {"Type": "Wait", "Seconds": 60, "End": True}}))
    case(4, "stop-inline", stop_while_running("stop-inline", 2, {"items": ["a", "b"]}))
    case(4, "stop-dist", stop_while_running("stop-dist", 5, {"items": ["a", "b"]}, children=True))
    task = {"Type": "Task", "Resource": "arn:aws:states:::lambda:invoke", "End": True}
    machine("stop-task", "A", A={**task, "Parameters": {"FunctionName": FUNCTION_ARN, "Payload": {"mode": "sleep", "seconds": 6}}})
    machine("stop-retry", "A", A={**task, "Parameters": {"FunctionName": FUNCTION_ARN, "Payload": {"mode": "fail"}},
                                  "Retry": [{"ErrorEquals": ["States.ALL"], "IntervalSeconds": 60, "MaxAttempts": 1}]})
    case(4, "stop-task", stop_while_running("stop-task", 3), needs_lambda=True)
    case(4, "stop-retry", stop_while_running("stop-retry", 5), needs_lambda=True)


# ---------------------------------------------------------------- 3. ListExecutions

def probe_list(session):
    record = new_record()
    machine_arn = session.machine_arn("listed")
    ask = lambda title, **params: probe(record, title, "ListExecutions", **params)
    # 名前の順と始めた順を変えておく（並びがどちらによるかを見る）。
    expected = {}
    for name, go, status in [("e3", "ok", "SUCCEEDED"), ("e1", "fail", "FAILED"), ("e5", "wait", "RUNNING"),
                             ("e2", "wait", "ABORTED"), ("e4", "ok", "SUCCEEDED")]:
        arn = start(session, "listed", {"go": go}, name)
        expected[name] = status
        if status == "ABORTED":
            must("StopExecution", executionArn=arn)
        time.sleep(0.3)
    record["note"] = "始めた順は e3・e1・e5・e2・e4"
    # 一覧は結果整合なので、状態まで揃うのを待つ。
    until = time.monotonic() + 30
    while {e["name"]: e["status"] for e in must("ListExecutions", stateMachineArn=machine_arn)["executions"]} != expected:
        if time.monotonic() > until:
            record["note"] += "。30 秒待っても一覧が揃わなかった"
            break
        time.sleep(2)
    ask("既定", stateMachineArn=machine_arn)
    for status in ["RUNNING", "SUCCEEDED", "FAILED", "TIMED_OUT", "ABORTED", "PENDING_REDRIVE", "running", "BAD", ""]:
        ask(f"statusFilter: {status!r}", stateMachineArn=machine_arn, statusFilter=status)
    token, page, first = {}, 1, None
    while page < 6:
        answer = ask(f"maxResults: 2 の {page} ページ目", stateMachineArn=machine_arn, maxResults=2, **token)
        first = first or answer.get("nextToken")
        if not answer.get("nextToken"):
            break
        token, page = {"nextToken": answer["nextToken"]}, page + 1
    ask("maxResults がちょうど件数", stateMachineArn=machine_arn, maxResults=5)
    ask("maxResults: 1 と statusFilter: SUCCEEDED", stateMachineArn=machine_arn, maxResults=1, statusFilter="SUCCEEDED")
    if first:
        ask("続きを maxResults: 1 で", stateMachineArn=machine_arn, nextToken=first, maxResults=1)
        ask("続きを別の statusFilter で", stateMachineArn=machine_arn, nextToken=first, statusFilter="SUCCEEDED")
        ask("別のステートマシンの nextToken", stateMachineArn=session.machine_arn("never-run"), nextToken=first)
    for value in [0, -1, 1000, 1001, "1"]:
        ask(f"maxResults: {value!r}", stateMachineArn=machine_arn, maxResults=value)
    for value in ["", "abc"]:
        ask(f"nextToken: {value!r}", stateMachineArn=machine_arn, nextToken=value)
    ask("一度も流していないステートマシン", stateMachineArn=session.machine_arn("never-run"))
    ask("EXPRESS のステートマシン", stateMachineArn=session.machine_arn("express"))
    gone = session.machine_arn("no-such-machine")
    ask("無いステートマシン", stateMachineArn=gone)
    ask("版の付いた ARN（無い版）", stateMachineArn=machine_arn + ":1")
    ask("実行の ARN", stateMachineArn=missing_execution(session))
    ask("ARN でない", stateMachineArn="abc")
    ask("空文字列", stateMachineArn="")
    ask("stateMachineArn が無い")
    map_run = machine_arn.replace(":stateMachine:", ":mapRun:") + "/label:00000000-0000-0000-0000-000000000000"
    ask("無い mapRunArn", mapRunArn=map_run)
    ask("mapRunArn と stateMachineArn の両方", stateMachineArn=machine_arn, mapRunArn=map_run)
    ask("redriveFilter を stateMachineArn と", stateMachineArn=machine_arn, redriveFilter="REDRIVEN")
    ask("順: 無いステートマシン と 不正な statusFilter", stateMachineArn=gone, statusFilter="BAD")
    ask("順: 無いステートマシン と maxResults: 1001", stateMachineArn=gone, maxResults=1001)
    ask("順: 無いステートマシン と 不正な nextToken", stateMachineArn=gone, nextToken="abc")
    ask("順: 不正な ARN と 不正な statusFilter", stateMachineArn="abc", statusFilter="BAD")
    ask("順: 不正な ARN と maxResults: 1001", stateMachineArn="abc", maxResults=1001)
    ask("順: 不正な ARN と 不正な nextToken", stateMachineArn="abc", nextToken="abc")
    ask("順: 不正な statusFilter と maxResults: 1001", stateMachineArn=machine_arn, statusFilter="BAD", maxResults=1001)
    return record


# ---------------------------------------------------------------- 4. StopExecution

def probe_stop(session):
    record = new_record()
    ask = lambda title, **params: probe(record, title, "StopExecution", **params)
    given = {
        "error・cause 無し": {}, "両方": {"error": "MyError", "cause": "my cause"}, "error だけ": {"error": "MyError"},
        "cause だけ": {"cause": "my cause"}, "両方とも空文字列": {"error": "", "cause": ""},
        "両方とも null": {"error": None, "cause": None},
        "上限の長さ": {"error": "e" * 256, "cause": "c" * 32768},
    }
    started = {title: start(session, "waiting") for title in given}
    time.sleep(1)
    for title, extra in given.items():
        ask(title, executionArn=started[title], _missing=True, **extra)
        observe(record, title, started[title])
    aborted = started["両方"]
    ask("止めた実行をもう一度（error を変えて）", executionArn=aborted, error="Another", cause="another")
    observe(record, "もう一度止めた後", aborted)
    for key in ["pass-end", "fail"]:
        arn = start(session, key)
        wait_for(arn)
        ask(f"終わった実行（{key}）", executionArn=arn, error="Late", cause="late")
        observe(record, f"終わった実行（{key}）を止めた後", arn)
    live = start(session, "waiting")
    ask("error が 257 文字", executionArn=live, error="e" * 257)
    ask("cause が 32769 文字", executionArn=live, cause="c" * 32769)
    ask("error が数値", executionArn=live, error=1)
    must("StopExecution", executionArn=live)
    ask("無い実行", executionArn=missing_execution(session))
    ask("無いステートマシンの実行", executionArn=missing_execution(session, "no-such-machine"))
    ask("ステートマシンの ARN", executionArn=session.machine_arn("waiting"))
    ask("executionArn が無い")
    express = start(session, "express")
    ask("EXPRESS の実行", executionArn=express)
    for title, bad in bad_arns(session).items():
        ask(title, executionArn=bad)
    ask("順: 無い実行 と 長すぎる error", executionArn=missing_execution(session), error="e" * 257)
    ask("順: 不正な ARN と 長すぎる error", executionArn="abc", error="e" * 257)
    return record


def probe_stop_names(session):
    """同じ名前での StartExecution。走っている間と、止めた後。"""
    record = new_record()
    again = lambda title, text: probe(record, title, "StartExecution", stateMachineArn=session.machine_arn("waiting"),
                                      name="same", input=text)
    arn = start(session, "waiting", '{"x": 1}', "same")
    must("DescribeExecution", executionArn=arn)
    again("走っている間に、同じ入力", '{"x": 1}')
    again("走っている間に、空白だけ違う入力", '{"x":1}')
    again("走っている間に、別の入力", '{"x": 2}')
    probe(record, "止める", "StopExecution", executionArn=arn)
    again("止めた直後に、同じ入力", '{"x": 1}')
    wait_for(arn)
    time.sleep(1)
    again("止めた後に、同じ入力", '{"x": 1}')
    again("止めた後に、別の入力", '{"x": 2}')
    return record


def stop_while_running(key, after, given=None, children=False):
    def work(session):
        record = new_record()
        arn = start(session, key, given)
        time.sleep(after)
        probe(record, "止める", "StopExecution", executionArn=arn, error="MyError", cause="my cause")
        observe(record, "止めた後", arn, children)
        if NOT_READY[0] in json.dumps(record["executions"]):
            raise AwsError("ロールの許可の失敗が混ざった")
        return record
    return work


# ---------------------------------------------------------------- 5・6

def define_rest():
    machine("filter", "A", A=passing(Parameters={"r.$": base.FILTER}))
    values = {
        "null_status": [{"status": None}, {"status": "failed"}], "number_element": [1, {"status": "failed"}],
        "number_status": [{"status": 1}], "number_status_and_match": [{"status": 1}, {"status": "failed"}],
        "match_then_number": [{"status": "failed"}, {"status": 1}], "bool_status": [{"status": True}],
        "object_status": [{"status": {"k": 1}}], "array_status": [{"status": ["failed"]}],
        "string_element": ["failed", {"status": "failed"}], "null_element": [None, {"status": "failed"}],
        "nested_array": [[{"status": "failed"}], {"status": "failed"}],
    }
    for label, value in values.items():
        flow(5, "filter", {"results": value}, label=label)
    for label, value in {"number": 1, "bool": True, "object_with_number": {"status": 1}}.items():
        flow(5, "filter", {"results": value}, label=f"results_{label}")
    machine("filter-broken", "A", A=passing(Parameters={"r.$": "$.a.b[?(@.status=='failed')]"}))
    for label, value in {"parent_missing": {}, "parent_null": {"a": None}, "parent_string": {"a": "s"}}.items():
        flow(5, "filter-broken", value, label=label)

    wait = lambda **fields: {"Type": "Wait", **fields, "End": True}
    machine("wait-context", "A", A=wait(SecondsPath="$$.Execution.Input.s"))
    flow(6, "wait-context", {"s": 1}, label="ok")
    flow(6, "wait-context", {}, label="missing")
    flow(6, "wait-context", {"s": "abc"}, label="string")
    machine("wait-context-time", "A", A=wait(TimestampPath="$$.Execution.StartTime"))
    flow(6, "wait-context-time")
    for key, fields in {
        "wait-both": {"Seconds": 1, "SecondsPath": "$.s"}, "wait-none": {},
        "wait-seconds-timestamp": {"Seconds": 1, "Timestamp": "2020-01-01T00:00:00Z"},
        "wait-paths": {"SecondsPath": "$.s", "TimestampPath": "$.t"},
        "wait-bad-timestamp": {"Timestamp": "abc"}, "wait-bad-path": {"SecondsPath": "s"},
        "wait-filter-path": {"SecondsPath": "$.a[*]"}, "wait-no-end": {"Seconds": 1, "End": None},
        "wait-retry": {"Seconds": 1, "Retry": [{"ErrorEquals": ["States.ALL"]}]},
        "wait-parameters": {"Seconds": 1, "Parameters": {"a": 1}},
    }.items():
        state = {k: v for k, v in {**wait(), **fields}.items() if v is not None}
        machine(key, "A", A=state)
        flow(6, key, {"s": 1, "t": "2020-01-01T00:00:00Z"})


def define_all():
    define_history()
    define_probes()
    define_rest()


# ---------------------------------------------------------------- 作る・消す

class Session(base.Session):
    lambda_error = None  # Lambda の要る件を飛ばす理由
    function_made = True  # create-function が断られたと分かったときだけ False

    def function_arn(self):
        return f"arn:{self.partition}:lambda:{self.where}:function:{self.plan['name']}"

    def create_role(self):
        trust = {"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "sts:AssumeRole",
                 "Principal": {"Service": ["states.amazonaws.com", "lambda.amazonaws.com"]}}]}
        states = f"arn:{self.partition}:states:{self.where}"
        policy = {"Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": ["states:StartExecution"], "Resource": f"{states}:stateMachine:{self.plan['name']}-*"},
            {"Effect": "Allow", "Action": ["states:DescribeExecution", "states:StopExecution"],
             "Resource": f"{states}:execution:{self.plan['name']}-*"},
            {"Effect": "Allow", "Action": ["lambda:InvokeFunction"], "Resource": self.function_arn() + "*"}]}
        name = self.plan["role_name"]
        role = aws("iam", "create-role", RoleName=name, AssumeRolePolicyDocument=json.dumps(trust))
        aws("iam", "put-role-policy", RoleName=name, PolicyName="measure", PolicyDocument=json.dumps(policy))
        return role["Role"]["Arn"]

    def create_function(self, role_arn):
        packed = io.BytesIO()
        with zipfile.ZipFile(packed, "w") as archive:
            entry = zipfile.ZipInfo("index.py")
            entry.external_attr = 0o644 << 16
            archive.writestr(entry, FUNCTION)
        until = time.monotonic() + 45
        while True:
            try:
                aws("lambda", "create-function", FunctionName=self.plan["name"], Runtime="python3.13", Role=role_arn,
                    Handler="index.handler", Timeout=10, Code={"ZipFile": base64.b64encode(packed.getvalue()).decode()})
                break
            except AwsError as error:  # ロールが行き渡るまでは「引き受けられない」と断られる
                if "cannot be assumed" not in str(error) or time.monotonic() > until or base.stopping.is_set():
                    self.function_made = False
                    raise
                time.sleep(3)
        while aws("lambda", "get-function-configuration", FunctionName=self.plan["name"]).get("State") != "Active":
            if time.monotonic() > until + 30 or base.stopping.is_set():
                raise AwsError("Lambda 関数が使えるようにならない")
            time.sleep(1)

    def create(self, key, role_arn, patience=20):
        """作れれば None、定義が弾かれたらその応答。ロールの行き渡りの遅れは patience 秒まで待つ。"""
        definition = json.dumps(machines[key]).replace(FUNCTION_ARN, self.function_arn())
        kind = "EXPRESS" if key in EXPRESS else "STANDARD"
        until = time.monotonic() + patience
        while True:
            status, body = call("CreateStateMachine", {"name": f"{self.plan['name']}-{key}", "type": kind,
                                                       "roleArn": role_arn, "definition": definition})
            if status == 200:
                return None
            if "InvalidDefinition" in json.dumps(body):
                return body
            if time.monotonic() > until or base.stopping.is_set():
                raise AwsError(f"作れない: {status} {json.dumps(body, ensure_ascii=False)}")
            time.sleep(2)

    def canary(self, key, given, role_arn):
        """ロールの許可が行き渡るまで、同じ定義を流し続ける。"""
        refused = self.create(key, role_arn, patience=60)
        if refused:
            raise AwsError(f"確認用の定義 {key} が弾かれた: {refused}")
        until = time.monotonic() + 60
        while True:
            state = wait_for(start(self, key, given))
            if state["status"] == "SUCCEEDED":
                return
            if time.monotonic() > until:
                raise AwsError(f"{key} の準備ができない: {state.get('error')}: {state.get('cause')}")
            time.sleep(2)

    def cleanup(self, interrupted):
        # 走らせたままにした実行があるので、いつも止めてから消す。
        left = super().cleanup(interrupted=True)
        try:
            aws("lambda", "delete-function", FunctionName=self.plan["name"])
        except AwsError as error:
            # 作れなかった環境では、消す許可も無いことがある。作れたのに消せないときだけ残りとする。
            if "ResourceNotFound" not in str(error) and self.function_made:
                left.append(f"function {self.plan['name']}: {error}")
        return left


def perform(session, entry):
    result = {"item": entry["item"], "id": entry["id"]}
    if entry["needs_lambda"] and session.lambda_error:
        return {**result, "skipped": "Lambda 関数を作れなかった"}
    try:
        if entry["needs_lambda"]:
            with lambda_slots:
                return {**result, **entry["work"](session)}
        return {**result, **entry["work"](session)}
    except Exception as error:  # 1 件の失敗でほかを止めない
        return {**result, "unmeasured": f"{type(error).__name__}: {error}"}


# ---------------------------------------------------------------- まとめ

def compact(value, limit=1500):
    text = json.dumps(value, ensure_ascii=False)
    return text if len(text) <= limit else f"{text[:limit]}…（全 {len(text)} 文字）"


def describe_event(event, began):
    fields = {k: v for k, v in event.items() if k not in ("id", "previousEventId", "type", "timestamp")}
    return (f"    - {event['id']} ←{event.get('previousEventId', '（無し）')} {event['type']}"
            f" +{event['timestamp'] - began:.3f}s `{compact(fields)}`")


def summarize(session, results, refused, took, left):
    count = lambda field: sum(field in r for r in results)
    lines = [
        "# issue #30 の実測の要約", "",
        f"- 日時: {datetime.datetime.now().astimezone().isoformat(timespec='seconds')} / 所要 {took:.0f} 秒",
        f"- Step Functions の呼び出し {base.call_count} 回、ステートマシン {len(machines)} 個（うち作成で弾かれた {len(refused)} 個）、{len(results)} 件",
        f"- 後始末: {'残りなし' if not left else '残りあり（下の一覧）'}",
        f"- 未測定 {count('unmeasured')} 件、飛ばした {count('skipped')} 件（Lambda: {session.lambda_error or '作れた'}）",
        "- アカウント ID・リージョン・呼び出した人の名前は伏せてある。長い値は途中で切ってあり、全体は results.json にある。",
    ]
    lines += [f"  - 残り: {message}" for message in left]
    for item, title in ITEMS.items():
        lines += ["", f"## {item}. {title}"]
        for result in [r for r in results if r["item"] == item]:
            key = result["id"].split("/")[0]
            lines += ["", f"### {result['id']}", ""]
            if key in machines:
                lines.append(f"- 定義: `{json.dumps(machines[key], ensure_ascii=False)}`")
            for field, name in [("unmeasured", "未測定"), ("skipped", "飛ばした"), ("note", "注"), ("refused", "作成で弾かれた")]:
                if field in result:
                    lines.append(f"- {name}: {compact(result[field])}")
            for found in result.get("probes", []):
                lines += [f"- **{found['title']}** {found['operation']} `{compact(found['request'], 400)}`",
                          f"  - {found['status']} `{compact(found['body'], 2500)}`"]
            for execution in result.get("executions", []):
                state = execution["describe"]
                lines += [f"- **{execution['title']}** {state['status']}", f"  - describe `{compact(state)}`", "  - 履歴"]
                lines += [describe_event(event, state["startDate"]) for event in execution["events"]]
    text = "\n".join(lines) + "\n"
    text = text.replace(session.plan["caller"], "<caller>")
    if os.environ.get("ROLE_ARN"):
        text = text.replace(os.environ["ROLE_ARN"], "<role>")
    return text.replace(session.plan["account"], base.MASKED_ACCOUNT).replace(session.plan["region"], "<region>")


# ---------------------------------------------------------------- 入口

def measure_all():
    began = time.monotonic()
    account, region, partition, caller = base.preflight()
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    run_dir = Path.home() / "sfn-local-measurements" / "issue-30" / f"run-{stamp}"
    run_dir.mkdir(parents=True)
    given_role = os.environ.get("ROLE_ARN")
    name = f"{base.PREFIX}{stamp}"
    plan = {"account": account, "region": region, "partition": partition, "caller": caller, "name": name,
            "machines": list(machines), "role_name": None if given_role else name}
    (run_dir / "resources.json").write_text(json.dumps(plan, indent=1), encoding="utf-8")
    print(f"出力先: {run_dir}\nステートマシン {len(machines)} 個・{len(cases)} 件を流す（1〜2 分）\n"
          f"強制終了などで残ったときに消す: python3 {sys.argv[0]} cleanup {run_dir}", flush=True)

    session = Session(run_dir, plan)
    results, refused, left = [], {}, []
    try:
        role_arn = given_role or session.create_role()

        def ready_lambda():
            try:
                session.create_function(role_arn)
                session.canary("sdk-ok", {"x": 1}, role_arn)
            except Exception as error:  # Lambda が使えなくても、残りは測る
                session.lambda_error = str(error)
                print(f"Lambda の要る件は飛ばす: {error}", file=sys.stderr, flush=True)

        with ThreadPoolExecutor(max_workers=len(cases) + 4) as pool:
            try:
                waits = [pool.submit(ready_lambda), pool.submit(session.canary, "dist-ok", {"items": [1]}, role_arn)]
                for wait in waits:
                    wait.result()
                print(f"準備ができた（{time.monotonic() - began:.0f} 秒）", flush=True)
                lambda_only = {e["id"].split("/")[0] for e in cases if e["needs_lambda"]} if session.lambda_error else set()
                made = {key: pool.submit(session.create, key, role_arn) for key in machines
                        if key not in ("sdk-ok", "dist-ok") and key not in lambda_only}
                creation = {}
                for key, future in made.items():
                    try:
                        creation[key] = future.result()
                    except AwsError as error:
                        print(f"作れない: {key}: {error}", file=sys.stderr)
                refused = {key: body for key, body in creation.items() if body}
                futures = [(entry, None if entry["id"].split("/")[0] in refused else pool.submit(perform, session, entry))
                           for entry in cases]
                for entry, future in futures:
                    key = entry["id"].split("/")[0]
                    results.append(future.result() if future else
                                   {"item": entry["item"], "id": entry["id"], "refused": refused[key]})
            except BaseException:
                base.stopping.set()
                pool.shutdown(wait=True, cancel_futures=True)
                raise
    finally:
        for number in [signal.SIGINT, signal.SIGTERM, signal.SIGHUP]:
            signal.signal(number, signal.SIG_IGN)
        print("後始末をする（20 秒ほど。Ctrl-C は効かない）", flush=True)
        left = session.cleanup(interrupted=True)
        for message in left:
            print(f"残っている: {message}", file=sys.stderr)
        (run_dir / "results.json").write_text(json.dumps(results, ensure_ascii=False, indent=1), encoding="utf-8")
        text = summarize(session, results, refused, time.monotonic() - began, left)
        (run_dir / "summary.md").write_text(text, encoding="utf-8")
        bad = sum("unmeasured" in r for r in results)
        print(f"要約: {run_dir / 'summary.md'}（{time.monotonic() - began:.0f} 秒、呼び出し {base.call_count} 回、"
              f"未測定 {bad} 件、飛ばした {sum('skipped' in r for r in results)} 件）", flush=True)
    return 1 if left or bad else 0


def main():
    define_all()
    command = sys.argv[1:]
    if command == ["plan"]:
        for entry in cases:
            print(entry["item"], entry["id"], "Lambda" if entry["needs_lambda"] else "", sep="\t")
        print(f"ステートマシン {len(machines)} 個・{len(cases)} 件")
        return 0
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    signal.signal(signal.SIGHUP, lambda *_: sys.exit(129))
    if len(command) == 2 and command[0] == "cleanup":
        run_dir = Path(command[1])
        plan = json.loads((run_dir / "resources.json").read_text(encoding="utf-8"))
        os.environ["AWS_REGION"] = plan["region"]
        base.load_credentials()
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
