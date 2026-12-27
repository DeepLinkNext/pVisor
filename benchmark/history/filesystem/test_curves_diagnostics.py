"""Offline B-FS-DIAG contracts for retained trial inventories and counters."""

import copy
import json
import tempfile
import unittest
from pathlib import Path

import curves_diagnostics as DIAG


def encoded(prefix, record):
    return prefix + json.dumps(record) + "\n"


def measurement(units=0, calls=0, total_ns=0):
    return dict(
        units=units,
        calls=calls,
        total_ns=total_ns,
        max_ns=total_ns,
        latency_buckets=[calls, 0, 0, 0, 0],
    )


def profile(component, instance, *, final=False, values=None):
    return dict(
        schema=2,
        pid=1234,
        component=component,
        instance=instance,
        inclusive_spans=True,
        final_record=final,
        measurements={} if values is None else values,
    )


def registered_profiles():
    profiles = [
        profile(component, index + 1, final=True)
        for index, component in enumerate(sorted(DIAG.COMPONENTS))
    ]
    lines = [
        encoded(
            DIAG.START,
            {key: value for key, value in record.items() if key in ("pid", "component", "instance")}
            | {"schema": 1},
        )
        for record in profiles
    ]
    return profiles, lines


class CurvesDiagnosticContracts(unittest.TestCase):
    def test_startup_inventory_matches_unique_final_records_exactly(self):
        profiles, starts = registered_profiles()
        ends = [encoded(DIAG.REPORT, record) for record in profiles]
        self.assertEqual(DIAG.collect_profiles(starts + ends), profiles)
        for malformed in (
            starts + ends[:-1],
            starts + ends + [ends[0]],
            starts + starts[:1] + ends,
            starts[1:] + ends,
            starts + [encoded(DIAG.REPORT, profiles[0] | {"final_record": False})],
        ):
            with self.subTest(lines=malformed), self.assertRaises(ValueError):
                DIAG.collect_profiles(malformed)
        self.assertEqual(DIAG.collect_profiles([], expected_instances={}), [])
        with self.assertRaises(ValueError):
            DIAG.collect_profiles([])

    def test_cumulative_records_cannot_reset_or_follow_a_final_record(self):
        profiles, starts = registered_profiles()
        current = copy.deepcopy(profiles[0])
        current["final_record"] = False
        current["measurements"] = {"WRITE": measurement(units=9, calls=2, total_ns=100)}
        ends = [encoded(DIAG.REPORT, record) for record in profiles]
        with self.assertRaisesRegex(ValueError, "nonmonotonic"):
            DIAG.collect_profiles(starts + [encoded(DIAG.REPORT, current)] + ends)
        with self.assertRaisesRegex(ValueError, "final record"):
            DIAG.collect_profiles(starts + ends + [encoded(DIAG.REPORT, current)])

    def test_cell_phase_deltas_follow_saved_order_and_remove_only_marker_counts(self):
        final, _ = registered_profiles()
        lines = []
        for token in range(1, 5):
            snapshots = []
            for record in final:
                labels = {"work": measurement(units=token * 10)}
                if record["component"] == "virtio-fs-protocol":
                    labels.update(
                        IOCTL=measurement(calls=token), request_bytes=measurement(units=80 * token)
                    )
                if record["component"] == "virtio-fs-dispatch":
                    labels["direct_requests"] = measurement(units=token)
                snapshots.append(record | {"final_record": False, "measurements": labels})
                record["measurements"] = copy.deepcopy(labels)
            lines.append(
                encoded(DIAG.PHASE, dict(schema=1, scope="rootfs", token=token, profiles=snapshots))
            )
        rows = DIAG.collect_phases(lines, final, ["second", "first"], 1)
        self.assertEqual(len(rows), 8)
        self.assertEqual(
            {(r["id"], r["before_token"]) for r in rows}, {("second", 1), ("first", 3)}
        )
        for result in rows:
            self.assertEqual(result["raw_measurements"]["work"]["units"], 10)
            self.assertNotIn("max_ns", result["raw_measurements"]["work"])
            if result["component"] == "virtio-fs-protocol":
                self.assertEqual(result["raw_measurements"]["IOCTL"]["calls"], 1)
                self.assertEqual(result["measurements"]["IOCTL"]["calls"], 0)
                self.assertEqual(result["measurements"]["request_bytes"]["units"], 0)
        for malformed in (lines[:-1], lines + lines[:1]):
            with self.subTest(lines=malformed), self.assertRaises(ValueError):
                DIAG.collect_phases(malformed, final, ["second", "first"], 1)

    def test_disabled_or_missing_counters_are_distinct_from_explicit_zero(self):
        self.assertEqual(DIAG.host_writeback({}, False), {})
        with self.assertRaisesRegex(ValueError, "missing explicit"):
            DIAG.host_writeback({}, True)
        labels = {label: measurement() for label in DIAG.HOST_COUNTERS}
        labels["host_writeback_enabled"] = measurement(units=1)
        labels["host_writeback_queue_sessions"] = measurement(units=1)
        components = {"virtio-fs-overlay": labels}
        counters = DIAG.host_writeback(components, True)
        self.assertEqual(counters["host_writeback_backing_errors"], 0)
        labels["host_writeback_accepted_bytes"] = measurement(units=1)
        with self.assertRaisesRegex(ValueError, "completion counters"):
            DIAG.host_writeback(components, True)

    def test_batch_summary_preserves_trial_inventory_and_groups_final_counters(self):
        profiles, starts = registered_profiles()
        phase_lines = []
        for token in (1, 2):
            snapshots = []
            for record in profiles:
                labels = {}
                if record["component"] == "virtio-fs-protocol":
                    labels = dict(
                        IOCTL=measurement(calls=token), request_bytes=measurement(units=80 * token)
                    )
                if record["component"] == "virtio-fs-dispatch":
                    labels = dict(direct_requests=measurement(units=token))
                snapshots.append(record | {"final_record": False, "measurements": labels})
                record["measurements"] = copy.deepcopy(labels)
            phase_lines.append(
                encoded(DIAG.PHASE, dict(schema=1, scope="rootfs", token=token, profiles=snapshots))
            )
        overlay = next(record for record in profiles if record["component"] == "virtio-fs-overlay")
        overlay["measurements"].update({label: measurement() for label in DIAG.HOST_COUNTERS})
        for label, units in (
            ("enabled", 1),
            ("queue_sessions", 1),
            ("accepted_requests", 2),
            ("accepted_bytes", 8192),
            ("backing_bytes", 8192),
            ("queue_tasks", 2),
            ("backing_batches", 1),
            ("queue_batches", 1),
        ):
            overlay["measurements"]["host_writeback_" + label] = measurement(units=units)
        ends = [encoded(DIAG.REPORT, record) for record in profiles]
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            protocol = dict(
                benchmark_id="B-FS-DIAG",
                profiling=True,
                resident_rounds=1,
                conditions={"async": {"env": {"PVISOR_VM_FS_HOST_WRITEBACK": "1"}}},
                orders=[dict(pair=0, conditions=["async"], cell_order=["stream"])],
            )
            (root / "protocol.json").write_text(json.dumps(protocol))
            (root / "records.json").write_text(
                json.dumps([dict(pair=0, condition="async", valid=True)])
            )
            log = root / "trials/000-async/stderr.log"
            log.parent.mkdir(parents=True)
            log.write_text("".join(starts + phase_lines + ends))
            result = DIAG.summarize_batch(root)
            self.assertFalse(result["performance_samples"])
            self.assertEqual(len(result["trials"]), 1)
            self.assertEqual(len(result["trials"][0]["phase_rows"]), 4)
            self.assertEqual(result["conditions"].keys(), {"async"})
            self.assertEqual(result["total"], result["conditions"]["async"])
            self.assertEqual(
                result["trials"][0]["host_writeback"]["host_writeback_backing_bytes"], 8192
            )
            log.write_text("".join(starts + phase_lines + ends[:-1]))
            with self.assertRaisesRegex(ValueError, "inventory mismatch"):
                DIAG.summarize_batch(root)


if __name__ == "__main__":
    unittest.main()
