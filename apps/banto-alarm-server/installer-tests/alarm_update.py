#!/usr/bin/env python3
"""警報サーバーの Windows サービスの「新規」と「更新」の手順の駆動（#1439 P7c-2b）。

設計書 docs/alarm-server/alarm-server-design.md §6「P7c で決めたこと」の
「temp-scada のインストーラが呼ぶ順」（新規 ①〜⑧・更新 1〜9・更新の途中で失敗したとき）を、
インストーラの代わりに同じ順で呼ぶ。実 SCM に触るので、使い捨ての GitHub-hosted Windows ランナー
専用の `alarm_service_acceptance.py` からだけ呼ぶ。**開発 PC では実行しない**。

このファイルの純粋な部分（出力の行の読み取り・失敗後の戻し方の決め方）は SCM に触らず、
`test_alarm_update.py` で手元でも試せる。標準ライブラリのみ。

故障の注入は `Faults`（本番の手順には無い、試験のための口）:
  (a) corrupt_registered_exe  6 で登録済みのパスに壊れた中身の exe を置く（7 の install が失敗する）
  (b) fail_after_verify       8 で新しい版の status を確かめた後に失敗として扱う
  (c) break_temp_exe_after_failure  失敗の後の判定の前に一時の場所の新しい exe を壊す
  (d) hold_db_during_set_aside  set-aside-db の間、alarm-server.db を共有の削除なしで開いたまま掴む
  (e) treat_as_running        止める前に動いていなくても 8 で起動したとみなして起動する
                              （new-db の境界を作る**試験の口**。本番のインストーラは動いていなければ起動しない）
  (f) break_temp_exe_before_check  1 の check の前に一時の場所の新しい exe を壊す
  (g) fail_copy_after_move    6 で旧い exe を `.previous` へ移した後、書きかけを残して写しを例外にする
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
import time
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable, Optional

SERVICE_NAME = "BantoAlarmServer"
DEFAULT_LISTEN = "127.0.0.1:8725"
BROKEN_EXE_BYTES = b"this is not a PE file (acceptance fault injection)\n"

ACTION_NONE = "none"  # 何も変えていない（置き換える前に中止）
ACTION_EXE_ONLY = "exe-only"
ACTION_RESTORE = "restore"
ACTION_SET_ASIDE = "set-aside"
ACTION_UNRECOVERABLE = "unrecoverable"  # 戻せなかった（起動しない）
STEP_COPY = "6-copy"  # 6 の exe の写しの失敗（新しい版は起動していない）


# ---------------------------------------------------------------- 純粋な部分


def _find(output: str, key: str, value_re: str) -> Optional[str]:
    """出力から `key=<値>` の行の値を取る（行頭の `banto-alarm-server:` と `check:` は許す）。最後の 1 件。"""
    pattern = re.compile(
        r"^(?:banto-alarm-server:\s*)?(?:check:\s*)?" + re.escape(key) + r"=(" + value_re + r")",
        re.MULTILINE,
    )
    found = pattern.findall(output)
    return found[-1] if found else None


def parse_db_migration(output: str) -> Optional[str]:
    """`db-migration=` の値（none・new-db・apply・unknown・refused）。無ければ None。"""
    return _find(output, "db-migration", r"[a-z-]+")


def parse_db_state(output: str) -> Optional[str]:
    """`db-state=` の値（new-db・none・apply:<版,...>・refused・unknown）。無ければ None。"""
    return _find(output, "db-state", r"[a-z0-9:,-]+")


def parse_backup_file(output: str) -> Optional[str]:
    """`backup-file=` の値（パスか `none`）。無ければ None。"""
    return _find(output, "backup-file", r"\S+")


def parse_set_aside_dir(output: str) -> Optional[str]:
    """`set-aside-dir=` の値（パスか `none`）。無ければ None。"""
    return _find(output, "set-aside-dir", r"\S+")


def parse_rollback(output: str) -> Optional[tuple[str, bool]]:
    """`rollback=` と `rollback-determined=` の行。`rollback=` が無ければ None。"""
    action = _find(output, "rollback", r"[a-z-]+")
    if action is None:
        return None
    determined = _find(output, "rollback-determined", r"[a-z]+")
    return action, determined == "yes"


def backup_is_valid(backup_file: Optional[str], exists: Callable[[str], bool]) -> bool:
    """`restore` に使える控えか（`none` でなく、ファイルがある）。"""
    return bool(backup_file) and backup_file != "none" and exists(backup_file)


def parse_sc_pid(output: str) -> Optional[int]:
    """`sc.exe queryex` の `PID` の行。止まっていれば 0 なので None にする。"""
    match = re.search(r"^\s*PID\s*:\s*(\d+)", output, re.MULTILINE)
    pid = int(match.group(1)) if match else 0
    return pid or None


def split_listen(listen: str) -> tuple[str, int]:
    """`127.0.0.1:9000` を (ホスト, ポート) に分ける（IPv4 のみ）。"""
    host, _, port = listen.rpartition(":")
    return host, int(port)


def parse_listener_pids(netstat_output: str, host: str, port: int) -> list[int]:
    """`netstat -ano` の出力から、host:port（またはその bind を含む 0.0.0.0:port）で LISTENING の PID。"""
    pids: set[int] = set()
    for line in netstat_output.splitlines():
        parts = line.split()
        if len(parts) < 5 or parts[0].upper() != "TCP" or parts[3].upper() != "LISTENING":
            continue
        local = parts[1]
        if local in (f"{host}:{port}", f"0.0.0.0:{port}"):
            pids.add(int(parts[4]))
    return sorted(pids)


def pids_agree(service_pid: Optional[int], listener_pids: list[int]) -> bool:
    """待ち受けているのがサービスのプロセスだけ（別のプロセスの応答を成功にしない）。"""
    return service_pid is not None and bool(listener_pids) and set(listener_pids) == {service_pid}


@dataclass(frozen=True)
class Decision:
    action: str  # exe-only / restore / set-aside / unrecoverable
    determined: bool
    reason: str = ""


def decide_rollback(
    db_state_after_stop: Optional[str],
    rollback: Optional[tuple[str, bool]],
    backup_file: Optional[str],
    exists: Callable[[str], bool] = os.path.exists,
) -> Decision:
    """失敗後の戻し方を決める（設計 §6 の表と「`rollback=` の行が無いとき」）。

    - `rollback=` の行があればそれに従う（`rollback_for` の答え）。
    - 無いとき（引数の誤り・新しい exe が動かない）は、止めた直後の `db-state` だけで決める:
      `none` は exe-only（既存の DB には触らない）、`new-db` だけ set-aside、`apply:*`・`unknown` は
      有効な控えがあるときだけ restore。判定できなかったので determined は偽。
    - restore なのに有効な控えが無いときは、DB に触らず「戻せなかった」。
    """
    if rollback is not None:
        action, determined = rollback
    else:
        determined = False
        state = db_state_after_stop or "unknown"
        if state == "none":
            action = ACTION_EXE_ONLY
        elif state == "new-db":
            action = ACTION_SET_ASIDE
        else:  # apply:<版>・unknown（refused はここへ来る前に中止している）
            action = ACTION_RESTORE
    if action == ACTION_RESTORE and not backup_is_valid(backup_file, exists):
        return Decision(ACTION_UNRECOVERABLE, determined, "restore に使える DB の控えが無い")
    return Decision(action, determined)


# ---------------------------------------------------------------- 実行する部分


@dataclass
class CmdResult:
    label: str
    args: list[str]
    returncode: int
    stdout: str
    stderr: str

    @property
    def output(self) -> str:
        return self.stdout + "\n" + self.stderr

    def to_json(self) -> dict:
        return {
            "label": self.label,
            "args": [a for a in self.args],
            "returncode": self.returncode,
            "stdout": self.stdout,
            "stderr": self.stderr,
        }


def run_cmd(label: str, args: list[str], stdin_text: Optional[str] = None, timeout: int = 180) -> CmdResult:
    """コマンドを実行する。起動できない exe（壊れた中身など）は returncode -1 にする。"""
    try:
        proc = subprocess.run(
            args,
            input=stdin_text,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
        )
        return CmdResult(label, args, proc.returncode, proc.stdout or "", proc.stderr or "")
    except (OSError, subprocess.SubprocessError) as err:
        return CmdResult(label, args, -1, "", f"{type(err).__name__}: {err}")


def scm_state(name: str = SERVICE_NAME) -> str:
    """`sc query` の状態（RUNNING・STOPPED・START_PENDING など。無ければ MISSING）。"""
    res = run_cmd("sc-query", ["sc.exe", "query", name], timeout=30)
    if res.returncode == 1060:
        return "MISSING"
    match = re.search(r"STATE\s*:\s*\d+\s+([A-Z_]+)", res.stdout)
    return match.group(1) if match else "UNKNOWN"


def scm_wait(want: str, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if scm_state() == want:
            return True
        time.sleep(0.5)
    return scm_state() == want


def scm_stop(timeout: float = 90.0) -> bool:
    """止まっていれば True。動いていれば STOP して止まるまで待つ。"""
    if scm_state() == "STOPPED":
        return True
    run_cmd("sc-stop", ["sc.exe", "stop", SERVICE_NAME], timeout=30)
    return scm_wait("STOPPED", timeout)


def scm_start(timeout: float = 60.0) -> bool:
    if scm_state() == "RUNNING":
        return True
    run_cmd("sc-start", ["sc.exe", "start", SERVICE_NAME], timeout=60)
    return scm_wait("RUNNING", timeout)


def sha256_file(path: Path) -> Optional[str]:
    try:
        return hashlib.sha256(Path(path).read_bytes()).hexdigest()
    except OSError:
        return None


def service_pid(name: str = SERVICE_NAME) -> Optional[int]:
    return parse_sc_pid(run_cmd("sc-queryex", ["sc.exe", "queryex", name], timeout=30).stdout)


def listener_pids(host: str, port: int) -> list[int]:
    return parse_listener_pids(run_cmd("netstat", ["netstat.exe", "-ano", "-p", "TCP"], timeout=30).stdout, host, port)


def read_status(listen: str = DEFAULT_LISTEN, timeout: float = 3.0) -> Optional[dict]:
    try:
        with urllib.request.urlopen(f"http://{listen}/api/v1/status", timeout=timeout) as resp:
            return json.loads(resp.read().decode("utf-8"))
    except Exception:  # noqa: BLE001 - 起動待ちの間は接続の失敗が普通
        return None


def wait_status(
    expected_version: Optional[str], timeout: float = 60.0, listen: str = DEFAULT_LISTEN
) -> tuple[bool, Optional[dict], dict]:
    """`listen` の `status` の `version` が期待どおりで `engine` が返り、かつ待ち受けの PID が
    SCM のサービスの PID と一致するまで待つ。最後の照合の結果（証拠）も返す。"""
    host, port = split_listen(listen)
    deadline = time.monotonic() + timeout
    last: Optional[dict] = None
    evidence: dict = {"listen": listen, "port": port}
    while True:
        body = read_status(listen)
        if body is not None:
            last = body
            if (expected_version is None or body.get("version") == expected_version) and "engine" in body:
                spid = service_pid()
                lpids = listener_pids(host, port)
                evidence.update(
                    {"service_pid": spid, "listener_pids": lpids, "pid_match": pids_agree(spid, lpids), "version": body.get("version")}
                )
                if evidence["pid_match"]:
                    return True, body, evidence
        if time.monotonic() >= deadline:
            return False, last, evidence
        time.sleep(1.0)


@dataclass
class Faults:
    corrupt_registered_exe: bool = False  # (a)
    fail_after_verify: bool = False  # (b)
    break_temp_exe_after_failure: bool = False  # (c)
    hold_db_during_set_aside: bool = False  # (d)
    treat_as_running: bool = False  # (e) 試験の口
    break_temp_exe_before_check: bool = False  # (f)
    fail_copy_after_move: bool = False  # (g)

    def names(self) -> list[str]:
        return [k for k, v in self.__dict__.items() if v]


@dataclass
class UpdateResult:
    ok: bool = False
    failed_step: Optional[str] = None
    restored: str = ACTION_NONE  # none / exe-only / restore / set-aside / unrecoverable
    rollback_determined: Optional[bool] = None
    service_started_after: bool = False
    version_after: Optional[str] = None  # 最後に確かめた status の version（戻した後は旧い版）
    version_before_rollback: Optional[str] = None  # 戻す前に 8 で見た version（新しい版）
    db_migration: Optional[str] = None
    db_state_after_stop: Optional[str] = None
    backup_file: Optional[str] = None
    set_aside_dir: Optional[str] = None
    notes: list[str] = field(default_factory=list)
    status_checks: list[dict] = field(default_factory=list)  # status の確認と PID の照合の証拠
    exe_sha256: dict = field(default_factory=dict)  # 登録先の exe の SHA-256（更新の前・後・戻した後）
    commands: list[CmdResult] = field(default_factory=list)

    def to_json(self) -> dict:
        data = {k: v for k, v in self.__dict__.items() if k != "commands"}
        data["commands"] = [c.to_json() for c in self.commands]
        return data


class Installer:
    """インストーラの代わり。`registered_exe` は SCM に登録した exe のパス（登録後は動かさない）。"""

    def __init__(self, registered_exe: Path, work_dir: Path, data_dir: Path, listen: str = DEFAULT_LISTEN):
        self.listen = listen  # 設定の listen（status の確かめ先。fresh_install で設定した値に合わせる）
        self.registered_exe = registered_exe
        self.work_dir = work_dir
        self.data_dir = data_dir

    # ---- 新規（設計 ①〜⑧）

    def fresh_install(
        self,
        exe_src: Path,
        config_text_for: Callable[[Path, str], str],
        password: str,
        create_admin: bool = True,
        start: bool = True,
        expected_version: Optional[str] = None,
        listen: str = DEFAULT_LISTEN,
    ) -> UpdateResult:
        res = UpdateResult()
        self.listen = listen
        exe = str(self.registered_exe)

        def step(label: str, args: list[str], stdin_text: Optional[str] = None) -> bool:
            cmd = run_cmd(label, args, stdin_text)
            res.commands.append(cmd)
            if cmd.returncode != 0:
                res.failed_step = label
                return False
            return True

        self.registered_exe.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(exe_src, self.registered_exe)  # ①
        res.exe_sha256["installed"] = sha256_file(self.registered_exe)
        if not step("2-install", [exe, "install"]):
            return res
        if not step("3-prepare-tls", [exe, "prepare-tls", "--if-missing"]):
            return res
        cert = self.data_dir / "tls" / "alarm-server.crt"  # ④ 設定（API キーが要るのでインストーラは書かない。試験は自分で書く）
        try:
            (self.data_dir / "banto-alarm-server.toml").write_text(config_text_for(cert, listen), encoding="utf-8")
        except OSError as err:
            res.failed_step = "4-write-config"
            res.notes.append(str(err))
            return res
        if not step("5-prepare-place", [exe, "prepare-place"]):
            return res
        if create_admin and not step(
            "6-create-admin", [exe, "create-admin", "--username", "acceptance"], stdin_text=password + "\n"
        ):
            return res
        if start:
            if not scm_start():
                res.failed_step = "7-start"
                return res
            ok, body, ev = wait_status(expected_version, 60.0, self.listen)
            res.status_checks.append({"stage": "fresh", "ok": ok, **ev})
            res.version_after = (body or {}).get("version")
            if not ok:
                res.failed_step = "8-status"
                return res
            res.service_started_after = True
        res.ok = True
        return res

    # ---- 更新（設計 1〜9 と失敗のとき）

    def update(
        self,
        new_exe_src: Path,
        old_version: str,
        new_version: str,
        faults: Faults,
        db_holder: Optional[Callable[[], object]] = None,
    ) -> UpdateResult:
        res = UpdateResult()
        tmp_dir = self.work_dir / "update-tmp"
        shutil.rmtree(tmp_dir, ignore_errors=True)
        tmp_dir.mkdir(parents=True)
        tmp_new = tmp_dir / "banto-alarm-server.exe"
        previous = self.registered_exe.with_name(self.registered_exe.name + ".previous")
        reg = str(self.registered_exe)
        new = str(tmp_new)

        def run(label: str, args: list[str], stdin_text: Optional[str] = None) -> CmdResult:
            cmd = run_cmd(label, args, stdin_text)
            res.commands.append(cmd)
            return cmd

        # 1 止める前の確かめ
        shutil.copyfile(new_exe_src, tmp_new)
        if faults.break_temp_exe_before_check:
            tmp_new.write_bytes(BROKEN_EXE_BYTES)
        for label, args in (("1-prepare-tls", [new, "prepare-tls", "--if-missing"]), ("1-check", [new, "check"])):
            cmd = run(label, args)
            if cmd.returncode != 0:
                res.failed_step = label
                res.notes.append("何も止めずに中止")
                return res
            if label == "1-check":
                res.db_migration = parse_db_migration(cmd.output)  # 2
        fp_before = run("1-tls-fingerprint", [new, "tls-fingerprint"])
        if fp_before.returncode != 0:
            res.failed_step = "1-tls-fingerprint"
            return res

        # 3 止める前に動いていたか
        was_running = scm_state() == "RUNNING"
        if faults.treat_as_running and not was_running:
            was_running = True
            res.notes.append("試験の口 (e): 動いていなかったが 8 で起動したとみなす")

        # 4 止める
        if not scm_stop():
            res.failed_step = "4-stop"
            if was_running and scm_state() != "RUNNING":
                scm_start()
            return res

        def restart_old_and_fail(step_label: str) -> UpdateResult:
            res.failed_step = step_label
            if was_running:
                res.service_started_after = scm_start()
            return res

        # 5 止めた直後の check（これを正とする）と、必要なら控え
        cmd = run("5-check", [new, "check"])
        if cmd.returncode != 0:
            return restart_old_and_fail("5-check")
        res.db_migration = parse_db_migration(cmd.output)
        res.db_state_after_stop = parse_db_state(cmd.output)
        if res.db_migration in ("apply", "unknown"):
            cmd = run("5-backup", [new, "backup"])
            res.backup_file = parse_backup_file(cmd.output)
            if cmd.returncode != 0:
                return restart_old_and_fail("5-backup")

        # 6 置き換え（旧い exe は成功を確かめるまで残す）。写しの失敗も戻しに入れる（新しい版は未起動）
        res.exe_sha256["before"] = sha256_file(self.registered_exe)
        try:
            os.replace(self.registered_exe, previous)
            if faults.corrupt_registered_exe:
                self.registered_exe.write_bytes(BROKEN_EXE_BYTES)
            elif faults.fail_copy_after_move:
                self.registered_exe.write_bytes(BROKEN_EXE_BYTES[:8])  # 書きかけ
                res.notes.append("試験の口 (g): 旧い exe を移した後に写しを例外にした")
                raise OSError("injected copy failure")
            else:
                shutil.copyfile(tmp_new, self.registered_exe)
        except OSError as err:
            res.failed_step = STEP_COPY
            res.notes.append(f"6 の置き換えに失敗: {err}")
            return self._roll_back_copy_failure(res, previous, old_version, was_running)
        res.exe_sha256["after"] = sha256_file(self.registered_exe)

        # 7 install（登録済みなら起動種別・exe・ACL は変えない）→ prepare-tls
        failed = None
        for label, args in (("7-install", [reg, "install"]), ("7-prepare-tls", [new, "prepare-tls", "--if-missing"])):
            if run(label, args).returncode != 0:
                failed = label
                break

        # 8 起動して status の version を確かめる
        if failed is None and was_running:
            if not scm_start():
                failed = "8-start"
            else:
                ok, body, ev = wait_status(new_version, 60.0, self.listen)
                res.status_checks.append({"stage": "8-new", "ok": ok, **ev})
                res.version_after = (body or {}).get("version")
                if not ok:
                    failed = "8-status"
                else:
                    fp_after = run("8-tls-fingerprint", [new, "tls-fingerprint"])
                    if fp_after.returncode != 0 or _fp_line(fp_after.output) != _fp_line(fp_before.output):
                        failed = "8-tls-fingerprint"
                    elif faults.fail_after_verify:
                        failed = "8-injected-failure"
                        res.notes.append("試験の口 (b): status の確認の後に失敗として扱う")

        if failed is None:
            # 9 成功: 旧い exe の控えと一時の場所を消す（DB の控えは残す）
            previous.unlink(missing_ok=True)
            shutil.rmtree(tmp_dir, ignore_errors=True)
            res.ok = True
            res.service_started_after = scm_state() == "RUNNING"
            return res

        res.failed_step = failed
        return self._roll_back(res, run, tmp_new, previous, old_version, was_running, faults, db_holder)

    def _roll_back(self, res, run, tmp_new: Path, previous: Path, old_version, was_running, faults, db_holder):
        new = str(tmp_new)
        reg = str(self.registered_exe)
        res.version_before_rollback = res.version_after
        if not scm_stop():
            res.restored = ACTION_UNRECOVERABLE
            res.notes.append("失敗の後にサービスを止められない: 起動しない")
            return res
        if faults.break_temp_exe_after_failure:
            tmp_new.write_bytes(BROKEN_EXE_BYTES)
            res.notes.append("試験の口 (c): 失敗の後に一時の場所の新しい exe を壊した")
        args = [new, "check"]
        if res.db_state_after_stop:
            args += ["--after-stop", res.db_state_after_stop]
        chk = run("rollback-check", args)
        decision = decide_rollback(res.db_state_after_stop, parse_rollback(chk.output), res.backup_file)
        res.rollback_determined = decision.determined
        if not previous.exists():
            res.restored = ACTION_UNRECOVERABLE
            res.notes.append("旧い exe の控えが無い")
            return res
        os.replace(previous, self.registered_exe)  # 旧い exe を同じパスへ戻す（どの場合も）

        if decision.action == ACTION_UNRECOVERABLE:
            res.restored = ACTION_UNRECOVERABLE
            res.notes.append(decision.reason)
            return res
        if decision.action == ACTION_RESTORE:
            cmd = run("rollback-restore", [reg, "restore", "--from", res.backup_file or ""])
            if cmd.returncode != 0:
                res.restored = ACTION_UNRECOVERABLE
                res.notes.append("restore が失敗: 起動しない")
                return res
        elif decision.action == ACTION_SET_ASIDE:
            holder = db_holder() if (faults.hold_db_during_set_aside and db_holder) else None
            try:
                cmd = run("rollback-set-aside", [new, "set-aside-db"])
            finally:
                if holder is not None and hasattr(holder, "close"):
                    holder.close()
            res.set_aside_dir = parse_set_aside_dir(cmd.output)
            if cmd.returncode != 0 or res.set_aside_dir is None:
                res.restored = ACTION_UNRECOVERABLE
                res.notes.append("set-aside-db が失敗: 起動しない")
                return res
        res.restored = decision.action

        res.exe_sha256["rolled_back"] = sha256_file(self.registered_exe)
        self._restart_old(res, old_version, was_running)
        return res

    def _restart_old(self, res, old_version, was_running) -> None:
        """動いていたなら旧い版を起動し、待ち受けの PID をサービスと照合して status を確かめる。"""
        if not was_running:
            return
        res.service_started_after = scm_start()
        ok, body, ev = wait_status(old_version, 60.0, self.listen)
        res.status_checks.append({"stage": "rolled-back", "ok": ok, **ev})
        res.version_after = (body or {}).get("version")
        if not ok:
            res.notes.append("戻した旧い版が status に答えない（または PID が一致しない）")

    def _roll_back_copy_failure(self, res, previous: Path, old_version, was_running):
        """6 で写しが失敗したとき。新しい版は起動していないので DB には触らない。
        登録先の書きかけを消して旧い exe を同じパスへ戻し、動いていたなら旧い版を起動する。"""
        reg = self.registered_exe
        try:
            if previous.exists():
                reg.unlink(missing_ok=True)
                os.replace(previous, reg)
            elif not reg.exists():
                raise OSError("旧い exe の控えも登録先の exe も無い")
        except OSError as err:
            res.restored = ACTION_UNRECOVERABLE
            res.notes.append(f"旧い exe を戻せない: {err}")
            return res
        res.restored = ACTION_EXE_ONLY
        res.exe_sha256["rolled_back"] = sha256_file(reg)
        self._restart_old(res, old_version, was_running)
        return res


def _fp_line(output: str) -> str:
    """tls-fingerprint の出力から指紋の行（SHA-256 を含む行）だけ取る。"""
    return "\n".join(line.strip() for line in output.splitlines() if re.search(r"[0-9A-F]{2}(:[0-9A-F]{2}){31}", line))
