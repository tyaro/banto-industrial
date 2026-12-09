#!/usr/bin/env python3
"""警報サーバーの Windows サービスの新規・更新・戻しの実 SCM 受入試験（#1439 P7c-2b）。

!!! 開発 PC では絶対に実行しない !!!
実 `%ProgramFiles%/BantoAlarmServer`・`%ProgramData%/BantoAlarmServer`・サービス BantoAlarmServer を
作って消す。使い捨ての GitHub-hosted Windows ランナーでだけ
`.github/workflows/alarm-server-service-acceptance.yml` から走らせる。ローカルで走らせてよいのは
`test_alarm_update.py`（純粋部分）だけ。

シナリオ（各シナリオの前にサービスを uninstall して置き場を消し、旧い版で「新規」をやり直す）:
  S0 新規 / S1 正常な更新 / S2 止める前の check の失敗 / S3 起動の前の失敗（exe-only）/
  S4 apply で起動後の失敗（restore）/ S5 new-db で起動後の失敗（set-aside）/
  S6 退避の失敗（戻せなかった・起動しない）/ S7 none で判定用の exe が動かない（exe-only・判定できず）/
  S8 6 で旧い exe を移した後に写しが失敗（旧い exe を戻す・DB に触れない）
  S1 は listen = "127.0.0.1:9000" で回す。status の確認は設定の listen へ行い、待ち受けの PID を
  `sc queryex` のサービスの PID と照合する（別のプロセスの応答を成功にしない）
手順は `alarm_update.py`（設計書 §6「P7c で決めたこと」のとおり）。履歴の id は、サービスが握る DB を
db と -wal を写して読む（status は id を出さず、詳細は認証が要るため）。
証拠は proof/evidence.json。標準ライブラリのみ。
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import secrets
import shutil
import sqlite3
import sys
import tempfile
import time
import traceback
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import alarm_update as au  # noqa: E402

ENV_MARK = "BANTO_1439_ALARM_ACCEPT"
ENV_MARK_VALUE = "github-hosted-disposable-only-v1"
FIXTURE_SUFFIX = "+update-test-fixture"

PROGRAM_FILES = Path(os.environ.get("ProgramFiles", "C:/Program Files"))
PROGRAM_DATA = Path(os.environ.get("ProgramData", "C:/ProgramData"))
REGISTERED_EXE = PROGRAM_FILES / "BantoAlarmServer" / "banto-alarm-server.exe"
DATA_DIR = PROGRAM_DATA / "BantoAlarmServer"


def refuse_unless_disposable() -> None:
    problems = []
    if os.environ.get("GITHUB_ACTIONS") != "true":
        problems.append("GITHUB_ACTIONS != true")
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        problems.append("RUNNER_ENVIRONMENT != github-hosted")
    if os.environ.get("RUNNER_OS") != "Windows":
        problems.append("RUNNER_OS != Windows")
    if os.environ.get(ENV_MARK) != ENV_MARK_VALUE:
        problems.append(f"{ENV_MARK} が無い")
    try:
        if not ctypes.windll.shell32.IsUserAnAdmin():  # type: ignore[attr-defined]
            problems.append("管理者でない")
    except Exception:  # noqa: BLE001
        problems.append("管理者かを確かめられない")
    if problems:
        print("使い捨ての GitHub-hosted Windows ランナー以外では実行しません: " + ", ".join(problems), file=sys.stderr)
        sys.exit(2)


def config_text(cert_path: Path, listen: str = au.DEFAULT_LISTEN) -> str:
    """Hub が無くても起動できる最小の設定。Hub の PEM の代わりに自分の自己署名の証明書を pin にする
    （Hub へは繋がらないまま起動し、status は返る）。"""
    pem = cert_path.read_text(encoding="ascii").strip()
    return (
        'hub_id = "acceptance-hub"\n'
        # トップレベルのキーなので [hub] より前に書く（S1 は 127.0.0.1:9000）。
        f'listen = "{listen}"\n'
        "[hub]\n"
        'url = "https://127.0.0.1:8723"\n'
        'api_key = "bh_acceptance.test"\n'
        'tls_pinned_certs = ["""\n' + pem + '\n"""]\n'
    )


def remove_tree(path: Path) -> None:
    for _ in range(5):
        shutil.rmtree(path, ignore_errors=True)
        if not path.exists():
            return
        au.run_cmd("takeown", ["takeown.exe", "/f", str(path), "/r", "/d", "y"], timeout=120)
        au.run_cmd("icacls", ["icacls.exe", str(path), "/grant", "Administrators:(OI)(CI)F", "/t", "/c", "/q"], timeout=120)
        time.sleep(1)
    if path.exists():
        raise RuntimeError(f"{path} を消せません")


def reset() -> None:
    """サービスを uninstall し、置き場と exe を消す。"""
    au.scm_stop(60)
    if au.scm_state() != "MISSING":
        if REGISTERED_EXE.exists():
            au.run_cmd("uninstall", [str(REGISTERED_EXE), "uninstall"], timeout=120)
        if au.scm_state() != "MISSING":
            au.run_cmd("sc-delete", ["sc.exe", "delete", au.SERVICE_NAME], timeout=60)
        deadline = time.monotonic() + 30
        while au.scm_state() != "MISSING" and time.monotonic() < deadline:
            time.sleep(1)
    if au.scm_state() != "MISSING":
        raise RuntimeError("サービスの登録を消せません")
    if DATA_DIR.exists():
        remove_tree(DATA_DIR)
    if REGISTERED_EXE.parent.exists():
        remove_tree(REGISTERED_EXE.parent)


def history_id() -> str | None:
    """DB の履歴の id。サービスが握っていても読めるよう db と -wal を写して開く。"""
    row = read_db("SELECT history_id FROM history WHERE singleton = 1")
    return row[0] if isinstance(row, tuple) and row else (row if isinstance(row, str) else None)


def migration_versions() -> list | str:
    """`_sqlx_migrations` の版（同じ読み方）。読めなければ `error:` の文字列。"""
    rows = read_db("SELECT version FROM _sqlx_migrations", all_rows=True)
    return rows if isinstance(rows, str) else [r[0] for r in rows]


def read_db(query: str, all_rows: bool = False):
    db = DATA_DIR / "alarm-server.db"
    if not db.exists():
        return [] if all_rows else None
    tmp = Path(tempfile.mkdtemp(prefix="hist-"))
    try:
        for suffix in ("", "-wal"):
            src = Path(str(db) + suffix)
            if src.exists():
                shutil.copyfile(src, tmp / ("copy.db" + suffix))
        con = sqlite3.connect(tmp / "copy.db")
        try:
            cur = con.execute(query)
            return cur.fetchall() if all_rows else cur.fetchone()
        finally:
            con.close()
    except Exception as err:  # noqa: BLE001
        return f"error:{err}"
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def backup_files() -> list[str]:
    d = DATA_DIR / "backups" / "alarm-server.db"
    return sorted(p.name for p in d.glob("*")) if d.exists() else []


def set_aside_dirs() -> list[str]:
    d = DATA_DIR / "backups"
    return sorted(p.name for p in d.glob("set-aside-*")) if d.exists() else []


class Scenario:
    def __init__(self, name: str):
        self.name = name
        self.checks: list[dict] = []
        self.data: dict = {}

    def check(self, label: str, ok: bool, detail=None) -> None:
        self.checks.append({"check": label, "ok": bool(ok), "detail": detail})

    @property
    def ok(self) -> bool:
        return bool(self.checks) and all(c["ok"] for c in self.checks)


def main() -> int:
    # ランナーのコンソールは cp1252 で、日本語のシナリオ名を print すると UnicodeEncodeError で落ちる。
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("--old-exe", type=Path)
    ap.add_argument("--new-exe", type=Path)
    ap.add_argument("--proof-dir", type=Path, required=True)
    ap.add_argument("--cleanup-only", action="store_true")
    args = ap.parse_args()
    refuse_unless_disposable()
    args.proof_dir.mkdir(parents=True, exist_ok=True)
    if args.cleanup_only:
        reset()
        return 0
    if not args.old_exe or not args.new_exe:
        ap.error("--old-exe と --new-exe が要ります")

    work = Path(tempfile.mkdtemp(prefix="alarm-acc-"))
    inst = au.Installer(REGISTERED_EXE, work, DATA_DIR)
    password = secrets.token_urlsafe(24)
    scenarios: list[Scenario] = []
    evidence = {"scenarios": [], "old_exe": str(args.old_exe), "new_exe": str(args.new_exe),
                "old_exe_sha256": au.sha256_file(args.old_exe), "new_exe_sha256": au.sha256_file(args.new_exe)}

    def save() -> None:
        evidence["scenarios"] = [
            {"name": s.name, "ok": s.ok, "checks": s.checks, "data": s.data} for s in scenarios
        ]
        (args.proof_dir / "evidence.json").write_text(json.dumps(evidence, ensure_ascii=False, indent=2), encoding="utf-8")

    cur = {"listen": au.DEFAULT_LISTEN}

    def status() -> dict | None:
        return au.read_status(cur["listen"])

    def fresh(sc: Scenario, exe: Path, expected: str | None, listen: str = au.DEFAULT_LISTEN, **kw) -> au.UpdateResult:
        reset()
        cur["listen"] = listen
        res = inst.fresh_install(exe, config_text, password, expected_version=expected, listen=listen, **kw)
        sc.data["fresh_install"] = res.to_json()
        sc.check("新規の手順が成功", res.ok, res.failed_step)
        return res

    def pid_checks(sc: Scenario, res: au.UpdateResult, stage: str, listen: str) -> None:
        """status の確認で、待ち受けの PID がサービスの PID と一致したこと（照合の結果は data に残る）。"""
        port = au.split_listen(listen)[1]
        hits = [c for c in res.status_checks if c.get("stage") == stage]
        last = hits[-1] if hits else {}
        sc.check(
            f"{stage}: {listen} の待ち受けの PID がサービスの PID と一致",
            bool(hits) and last.get("ok") is True and last.get("port") == port and last.get("pid_match") is True,
            last,
        )

    def sha_checks(sc: Scenario, res: au.UpdateResult, rolled_back: bool) -> None:
        sha = res.exe_sha256
        sc.check("登録先の exe の SHA-256 を証拠に残した", bool(sha.get("before")), sha)
        if rolled_back:
            sc.check("戻した後の exe が更新の前と同じ SHA-256", sha.get("rolled_back") == sha.get("before"), sha)

    def run(name: str, fn) -> None:
        sc = Scenario(name)
        scenarios.append(sc)
        try:
            fn(sc)
        except Exception:  # noqa: BLE001
            sc.check("例外なく完走", False, traceback.format_exc())
        save()

    versions: dict[str, str] = {}

    def s0(sc: Scenario) -> None:
        res = fresh(sc, args.old_exe, None)
        versions["old"] = res.version_after or ""
        versions["new"] = versions["old"] + FIXTURE_SUFFIX
        sc.check("status の version が旧い版（試験用の印なし）", bool(versions["old"]) and FIXTURE_SUFFIX not in versions["old"], versions["old"])
        migs = migration_versions()
        sc.data["migrations"] = migs
        sc.check("旧い版（配布用のビルド）の DB に試験の migration 9000001 が無い", isinstance(migs, list) and bool(migs) and 9000001 not in migs, migs)
        sc.data["history_id"] = history_id()
        sc.check("履歴の id を読める", bool(sc.data["history_id"]) and not str(sc.data["history_id"]).startswith("error"), sc.data["history_id"])

    def common(sc: Scenario, res: au.UpdateResult) -> None:
        sc.data["update"] = res.to_json()

    def s1(sc: Scenario) -> None:
        listen = "127.0.0.1:9000"  # 既定以外の listen でも確かめ先・PID の照合が効くこと
        fresh(sc, args.old_exe, versions["old"], listen=listen)
        before = history_id()
        res = inst.update(args.new_exe, versions["old"], versions["new"], au.Faults())
        common(sc, res)
        st = status() or {}
        sc.check("更新が成功", res.ok, res.failed_step)
        pid_checks(sc, res, "8-new", listen)
        sha_checks(sc, res, False)
        sc.check("更新の後の exe が新しい版の exe と同じ SHA-256", res.exe_sha256.get("after") == au.sha256_file(args.new_exe), res.exe_sha256)
        sc.check("status の version が新しい版", st.get("version") == versions["new"], st.get("version"))
        sc.check("db-migration が apply", res.db_migration == "apply", res.db_migration)
        sc.check("backups\\alarm-server.db に控え", len(backup_files()) >= 1, backup_files())
        sc.check("履歴の id が変わらない", history_id() == before, [before, history_id()])
        sc.check("旧い exe の控えを消した", not REGISTERED_EXE.with_name(REGISTERED_EXE.name + ".previous").exists())

    def update_case(sc: Scenario, faults: au.Faults, **kw):
        before = history_id()
        res = inst.update(args.new_exe, versions["old"], versions["new"], faults, db_holder=kw.get("db_holder"))
        common(sc, res)
        sc.data["history_before"] = before
        sc.data["history_after"] = history_id()
        return res, before

    def s2(sc: Scenario) -> None:
        fresh(sc, args.old_exe, versions["old"])
        res, before = update_case(sc, au.Faults(break_temp_exe_before_check=True))
        sc.check("失敗で終わる", not res.ok and (res.failed_step or "").startswith("1-"), res.failed_step)
        sc.check("何も止めず旧いサービスが動いたまま", au.scm_state() == "RUNNING", au.scm_state())
        sc.check("status の version が旧い版", (status() or {}).get("version") == versions["old"])
        sc.check("何も戻していない（none）", res.restored == au.ACTION_NONE, res.restored)
        sc.check("履歴の id が変わらない", history_id() == before)

    def s3(sc: Scenario) -> None:
        fresh(sc, args.old_exe, versions["old"])
        res, before = update_case(sc, au.Faults(corrupt_registered_exe=True))
        sc.check("失敗で終わる（7 の install）", not res.ok and res.failed_step == "7-install", res.failed_step)
        sc.check("戻し方が exe-only", res.restored == au.ACTION_EXE_ONLY, res.restored)
        sc.check("旧い版で起動", (status() or {}).get("version") == versions["old"] and res.service_started_after)
        pid_checks(sc, res, "rolled-back", cur["listen"])
        sha_checks(sc, res, True)
        sc.check("履歴の id が変わらない", history_id() == before, [before, history_id()])

    def s4(sc: Scenario) -> None:
        fresh(sc, args.old_exe, versions["old"])
        res, before = update_case(sc, au.Faults(fail_after_verify=True))
        sc.check("失敗で終わる（8 の後の失敗）", not res.ok and res.failed_step == "8-injected-failure", res.failed_step)
        sc.check("新しい版が一度は起動した（戻す前に 8 で見た version）", res.version_before_rollback == versions["new"], res.version_before_rollback)
        sc.check("戻した後の version が旧い版", res.version_after == versions["old"], res.version_after)
        pid_checks(sc, res, "8-new", cur["listen"])
        pid_checks(sc, res, "rolled-back", cur["listen"])
        sha_checks(sc, res, True)
        sc.check("戻し方が restore", res.restored == au.ACTION_RESTORE, res.restored)
        sc.check("判定できた", res.rollback_determined is True, res.rollback_determined)
        sc.check("旧い版で起動", (status() or {}).get("version") == versions["old"] and res.service_started_after)
        after = history_id()
        sc.check("履歴の id が新しくなる", bool(after) and after != before, [before, after])

    def s8(sc: Scenario) -> None:
        fresh(sc, args.old_exe, versions["old"])
        res, before = update_case(sc, au.Faults(fail_copy_after_move=True))
        previous = REGISTERED_EXE.with_name(REGISTERED_EXE.name + ".previous")
        sc.check("失敗で終わる（6 の写し）", not res.ok and res.failed_step == au.STEP_COPY, res.failed_step)
        sc.check("旧い exe が同じパスに戻った（SHA-256 が更新の前と同じ）", res.exe_sha256.get("rolled_back") == res.exe_sha256.get("before") == au.sha256_file(REGISTERED_EXE), res.exe_sha256)
        sc.check("旧い exe の控え（.previous）が残っていない", not previous.exists())
        sc.check("戻し方が exe-only（DB に触れない）", res.restored == au.ACTION_EXE_ONLY, res.restored)
        sc.check("新しい版は起動していない（8 を通っていない）", res.version_before_rollback is None and not any(c["stage"] == "8-new" for c in res.status_checks))
        sc.check("DB の restore・退避をしていない", not any(c.label.startswith("rollback-") for c in res.commands) and not set_aside_dirs())
        sc.check("履歴の id が変わらない", history_id() == before, [before, history_id()])
        sc.check("旧い版で起動", (status() or {}).get("version") == versions["old"] and res.service_started_after)
        pid_checks(sc, res, "rolled-back", cur["listen"])
        sha_checks(sc, res, True)

    def new_db_case(sc: Scenario, faults: au.Faults, holder=None):
        reset_res = fresh(sc, args.old_exe, None, create_admin=False, start=False)
        sc.check("DB がまだ無い", not (DATA_DIR / "alarm-server.db").exists())
        sc.check("サービスは止まっている", au.scm_state() == "STOPPED", au.scm_state())
        return update_case(sc, faults, db_holder=holder)

    def s5(sc: Scenario) -> None:
        res, _ = new_db_case(sc, au.Faults(treat_as_running=True, fail_after_verify=True))
        sc.check("db-migration が new-db", res.db_migration == "new-db", res.db_migration)
        sc.check("失敗で終わる", not res.ok and res.failed_step == "8-injected-failure", res.failed_step)
        sc.check("戻し方が set-aside", res.restored == au.ACTION_SET_ASIDE, res.restored)
        sc.check("backups\\set-aside-* が残る", len(set_aside_dirs()) >= 1, set_aside_dirs())
        sc.check("退避先に DB がある", any((DATA_DIR / "backups" / d / "alarm-server.db").exists() for d in set_aside_dirs()))
        sc.check("旧い版が新しい DB を作って起動", (status() or {}).get("version") == versions["old"] and res.service_started_after)
        sc.check("新しい DB ができている", (DATA_DIR / "alarm-server.db").exists())

    def s6(sc: Scenario) -> None:
        holders: list = []

        def hold():
            f = open(DATA_DIR / "alarm-server.db", "rb")
            holders.append(f)
            return f

        try:
            res, _ = new_db_case(sc, au.Faults(treat_as_running=True, fail_after_verify=True, hold_db_during_set_aside=True), holder=hold)
        finally:
            for f in holders:
                f.close()
        sc.check("失敗で終わる", not res.ok, res.failed_step)
        sc.check("戻せなかった", res.restored == au.ACTION_UNRECOVERABLE, res.restored)
        sc.check("起動しない（止まったまま）", au.scm_state() == "STOPPED" and not res.service_started_after, au.scm_state())

    def s7(sc: Scenario) -> None:
        fresh(sc, args.new_exe, versions["new"])
        before = history_id()
        res = inst.update(args.new_exe, versions["new"], versions["new"], au.Faults(fail_after_verify=True, break_temp_exe_after_failure=True))
        common(sc, res)
        sc.check("db-migration が none", res.db_migration == "none", res.db_migration)
        sc.check("止めた直後の db-state が none", res.db_state_after_stop == "none", res.db_state_after_stop)
        sc.check("判定用の exe が動かない（rollback-check が非ゼロ）", any(c.label == "rollback-check" and c.returncode != 0 for c in res.commands))
        sc.check("失敗で終わる", not res.ok and res.failed_step == "8-injected-failure", res.failed_step)
        sc.check("戻し方が exe-only", res.restored == au.ACTION_EXE_ONLY, res.restored)
        sc.check("判定できなかったと報告", res.rollback_determined is False, res.rollback_determined)
        sc.check("起動して version が新しい版", (status() or {}).get("version") == versions["new"] and res.service_started_after)
        sc.check("DB の控えを作っていない", res.backup_file is None)
        sc.check("履歴の id が変わらない", history_id() == before)

    run("S0 新規（旧い版）", s0)
    if versions.get("old"):
        for name, fn in (
            ("S1 正常な更新（旧→新）", s1),
            ("S2 止める前の check の失敗", s2),
            ("S3 起動の前の失敗（exe-only）", s3),
            ("S4 apply で起動後の失敗（restore）", s4),
            ("S5 new-db で起動後の失敗（set-aside）", s5),
            ("S6 退避の失敗（戻せなかった・起動しない）", s6),
            ("S7 none で判定用の exe が動かない（新→新）", s7),
            ("S8 6 の写しの失敗（旧い exe を戻す・DB に触れない）", s8),
        ):
            run(name, fn)
    else:
        print("S0 で旧い版の version を取れないので、以降は走らせません", file=sys.stderr)

    try:
        reset()  # 最後に uninstall
        final = au.scm_state() == "MISSING"
    except Exception as err:  # noqa: BLE001
        final = False
        evidence["cleanup_error"] = str(err)
    evidence["uninstalled"] = final
    save()
    for s in scenarios:
        print(f"{'OK ' if s.ok else 'NG '} {s.name}")
        for c in s.checks:
            if not c["ok"]:
                print(f"     NG: {c['check']} -> {c['detail']}")
    all_ok = bool(scenarios) and all(s.ok for s in scenarios) and len(scenarios) == 9 and final
    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main())
