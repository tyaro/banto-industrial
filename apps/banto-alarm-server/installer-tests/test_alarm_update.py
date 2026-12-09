"""alarm_update.py の純粋な部分の試験（SCM には触らない。手元でも走らせてよい）。"""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import alarm_update as au  # noqa: E402

BACKUP = r"C:\ProgramData\BantoAlarmServer\backups\alarm-server.db\banto-1.sqlite3"


def exists(_path: str) -> bool:
    return True


def missing(_path: str) -> bool:
    return False


class ParseTests(unittest.TestCase):
    def test_reads_the_lines_the_exe_prints(self):
        out = (
            "banto-alarm-server: check: db-migration=apply（この版は DB に migration 9000001 を新しく当てます）\n"
            "banto-alarm-server: db-state=apply:9000001\n"
            f"banto-alarm-server: backup-file={BACKUP}\n"
            "banto-alarm-server: set-aside-dir=C:/x/set-aside-1\n"
            "banto-alarm-server: rollback=restore\n"
            "banto-alarm-server: rollback-determined=no\n"
        )
        self.assertEqual(au.parse_db_migration(out), "apply")
        self.assertEqual(au.parse_db_state(out), "apply:9000001")
        self.assertEqual(au.parse_backup_file(out), BACKUP)
        self.assertEqual(au.parse_set_aside_dir(out), "C:/x/set-aside-1")
        self.assertEqual(au.parse_rollback(out), ("restore", False))

    def test_missing_lines_are_none(self):
        self.assertIsNone(au.parse_rollback("check: NG"))
        self.assertIsNone(au.parse_db_state(""))
        self.assertIsNone(au.parse_backup_file("nothing"))

    def test_none_and_new_db_values(self):
        self.assertEqual(au.parse_db_state("banto-alarm-server: db-state=new-db\n"), "new-db")
        self.assertEqual(au.parse_db_migration("check: db-migration=none（x）\n"), "none")
        self.assertEqual(au.parse_backup_file("banto-alarm-server: backup-file=none\n"), "none")


class DecideTests(unittest.TestCase):
    def d(self, state, rollback, backup=BACKUP, ex=exists):
        return au.decide_rollback(state, rollback, backup, ex)

    # --- 表の全行（rollback= の行がある）
    def test_none_is_exe_only(self):
        r = self.d("none", ("exe-only", True), None)
        self.assertEqual((r.action, r.determined), (au.ACTION_EXE_ONLY, True))

    def test_unchanged_apply_and_new_db_are_exe_only(self):
        for state in ("apply:9000001", "new-db"):
            r = self.d(state, ("exe-only", True), None if state == "new-db" else BACKUP)
            self.assertEqual((r.action, r.determined), (au.ACTION_EXE_ONLY, True))

    def test_applied_then_changed_is_restore(self):
        r = self.d("apply:9000001", ("restore", True))
        self.assertEqual((r.action, r.determined), (au.ACTION_RESTORE, True))

    def test_new_db_then_created_is_set_aside(self):
        r = self.d("new-db", ("set-aside", True), None)
        self.assertEqual((r.action, r.determined), (au.ACTION_SET_ASIDE, True))

    def test_undetermined_rows_keep_the_safe_side(self):
        r = self.d("apply:9000001", ("restore", False))
        self.assertEqual((r.action, r.determined), (au.ACTION_RESTORE, False))
        r = self.d("unknown", ("restore", False))
        self.assertEqual((r.action, r.determined), (au.ACTION_RESTORE, False))
        r = self.d("new-db", ("set-aside", False), None)
        self.assertEqual((r.action, r.determined), (au.ACTION_SET_ASIDE, False))

    def test_restore_without_a_valid_backup_is_unrecoverable(self):
        for backup in (None, "none"):
            r = self.d("apply:9000001", ("restore", True), backup)
            self.assertEqual(r.action, au.ACTION_UNRECOVERABLE)
        r = self.d("apply:9000001", ("restore", True), BACKUP, missing)
        self.assertEqual(r.action, au.ACTION_UNRECOVERABLE)

    # --- rollback= の行が無い（5 の db-state だけで決める）
    def test_no_rollback_line_none_is_exe_only(self):
        r = self.d("none", None, None)
        self.assertEqual((r.action, r.determined), (au.ACTION_EXE_ONLY, False))

    def test_no_rollback_line_new_db_is_set_aside(self):
        r = self.d("new-db", None, None)
        self.assertEqual((r.action, r.determined), (au.ACTION_SET_ASIDE, False))

    def test_no_rollback_line_apply_and_unknown_need_a_valid_backup(self):
        for state in ("apply:9000001", "unknown"):
            r = self.d(state, None)
            self.assertEqual((r.action, r.determined), (au.ACTION_RESTORE, False))
            self.assertEqual(self.d(state, None, None).action, au.ACTION_UNRECOVERABLE)
            self.assertEqual(self.d(state, None, "none").action, au.ACTION_UNRECOVERABLE)
            self.assertEqual(self.d(state, None, BACKUP, missing).action, au.ACTION_UNRECOVERABLE)

    def test_unknown_state_text_is_treated_as_unknown(self):
        self.assertEqual(self.d(None, None, None).action, au.ACTION_UNRECOVERABLE)


class PidTests(unittest.TestCase):
    NETSTAT = (
        "  TCP    0.0.0.0:135            0.0.0.0:0              LISTENING       900\n"
        "  TCP    127.0.0.1:9000         0.0.0.0:0              LISTENING       4321\n"
        "  TCP    127.0.0.1:9000         127.0.0.1:50000        ESTABLISHED     4321\n"
        "  TCP    127.0.0.1:8725         0.0.0.0:0              LISTENING       777\n"
    )

    def test_sc_pid(self):
        self.assertEqual(au.parse_sc_pid("STATE : 4 RUNNING\n        PID                : 4321\n"), 4321)
        self.assertIsNone(au.parse_sc_pid("        PID                : 0\n"))

    def test_listener_pids_by_port(self):
        self.assertEqual(au.parse_listener_pids(self.NETSTAT, "127.0.0.1", 9000), [4321])
        self.assertEqual(au.parse_listener_pids(self.NETSTAT, "127.0.0.1", 8725), [777])
        self.assertEqual(au.parse_listener_pids(self.NETSTAT, "127.0.0.1", 9999), [])
        self.assertEqual(au.split_listen("127.0.0.1:9000"), ("127.0.0.1", 9000))

    def test_other_process_is_not_a_match(self):
        self.assertTrue(au.pids_agree(4321, [4321]))
        self.assertFalse(au.pids_agree(4321, [777]))
        self.assertFalse(au.pids_agree(4321, [4321, 777]))
        self.assertFalse(au.pids_agree(None, [4321]))
        self.assertFalse(au.pids_agree(4321, []))


if __name__ == "__main__":
    unittest.main()
