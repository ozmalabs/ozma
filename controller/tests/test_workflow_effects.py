import pytest

from controller.workflow_effects import Node, UpdateJournal, Watch, run_effect_graph


@pytest.mark.asyncio
async def test_device_condition_can_notify_without_invoking_an_action():
    messages = []

    class Output:
        async def notify(self, text):
            messages.append(text)

        async def confirm(self, prompt):
            raise AssertionError("This graph has no confirmation")

    async def device_online():
        return True

    result = await run_effect_graph(
        {
            "observe": Node("wait", "online", "alert", "expired"),
            "alert": Node("notify", "The printer is online.", "done"),
            "done": Node("finish", "Complete"),
            "expired": Node("finish", "Timed out"),
        },
        "observe",
        interaction=Output(),
        actions={},
        watches={"online": Watch(device_online, interval=0, timeout=1)},
    )
    assert result == "Complete"
    assert messages == ["The printer is online."]


@pytest.mark.asyncio
async def test_progress_and_final_share_occurrence_and_deduplicate(tmp_path):
    import sqlite3

    checks = iter([False, False, True])
    messages = []
    journal = UpdateJournal(tmp_path / "updates.db")

    class Output:
        async def notify(self, text):
            messages.append(text)

    async def check():
        return next(checks)

    async def progress():
        return "eta:10", "Download ETA about ten minutes"

    await run_effect_graph(
        {"wait": Node("wait", "ready", "done", "expired"), "done": Node("finish", "Playable"),
         "expired": Node("finish", "Timed out")},
        "wait", interaction=Output(), actions={}, watches={"ready": Watch(check, 0, 1, progress)},
        on_update=journal.record,
    )
    assert messages == ["Download ETA about ten minutes"]
    with sqlite3.connect(journal.path) as db:
        rows = db.execute("SELECT occurrence, sequence FROM updates ORDER BY sequence").fetchall()
    assert rows == [(rows[0][0], 1), (rows[0][0], 2)]
