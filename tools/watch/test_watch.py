import os
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
from unittest.mock import patch

from watch import main, probe, update

state = {}


def tick(i, code):
    return update(state, "youtube", code, i * 21600)


assert not tick(1, 1)
assert not tick(1, 1)
assert not tick(2, 2)
assert "youtube/real" in tick(3, 1)
assert not tick(4, 2)
assert not tick(5, 2)
assert not tick(6, 2)
assert "again" in tick(7, 0)
assert not tick(8, 2)
assert not tick(9, 2)
assert "inconclusive" in tick(10, 2)
assert not tick(11, 1)
assert "again" in tick(12, 0)
assert not tick(13, 0)
assert not tick(14, 2)
assert not tick(15, 1)
assert "youtube/real" in tick(16, 2)
assert not update(state, "soundcloud", 1, 21600)

# Each run starts again from the file and the recipient only receives the transitions.
with (
    TemporaryDirectory(dir=".") as directory,
    patch.dict(os.environ, STATE_DIRECTORY=directory),
    patch("sys.argv", ["watch.py", "notifier"]),
    patch("watch.time.time") as now,
    patch("watch.subprocess.run") as run,
):
    for i, status in enumerate([1, 1, 1, 1, 0, 0], 1):
        now.return_value = i * 21600
        rows = '{"site":"youtube","code":%d}\n{"site":"soundcloud","code":0}' % status
        run.return_value = CompletedProcess([], status, stdout=rows.encode())
        main()
        main()
    messages = [call.kwargs["input"] for call in run.call_args_list if call.args[0] == ["notifier"]]
    assert len(run.call_args_list) == 8 and len(messages) == 2
    assert "youtube/real" in messages[0] and "again" in messages[1]
    run.return_value = CompletedProcess([], 1, stdout=b"")
    assert probe() == {"youtube": 2, "soundcloud": 2}
    run.reset_mock()
    assert probe(["audius=ausearch:test"]) == {}
    run.assert_not_called()
    assert probe(["youtube", "audius=ausearch:test"]) == {"youtube": 2}
    assert run.call_args.args[0] == ["clinkstone", "check", "youtube"]
    for code in [0, 1, 2]:
        run.return_value = CompletedProcess([], code, stdout=b'{"site":"example","code":%d}' % code)
        assert probe(["example=exsearch:Signal La"]) == {"example": code}
        assert run.call_args.args[0][-1] == "example=exsearch:Signal La"
