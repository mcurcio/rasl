"""The parity tools' coverage diff (tools/parity/coverage.py) runs on the committed files.

The CI parity job is non-blocking, so a crash of the tool itself (a test listed twice, a
malformed line) is caught here, in the blocking Python job.
"""

from pathlib import Path

import pytest
from tools.parity import coverage

ROOT = Path(__file__).resolve().parent.parent


def test_the_coverage_diff_reads_the_committed_files(monkeypatch: pytest.MonkeyPatch) -> None:
    """Every exemptions and renames file parses, no test is listed twice, and each domain's
    counts add up."""
    monkeypatch.chdir(ROOT)
    for domain in coverage.survey().values():
        done = domain.ported | set(domain.exempt) | set(domain.deferred)
        assert len(done) + len(domain.missing) == len(domain.tests), domain.name


def test_an_ignored_or_commented_out_rust_test_does_not_count(tmp_path: Path) -> None:
    """``#[ignore]`` before or after ``#[test]``, ``#[cfg_attr(.., ignore)]`` and a test inside a
    block comment are not tests; one in an inline module is also known by ``module::name``."""
    src = tmp_path / "src"
    src.mkdir()
    (src / "lib.rs").write_text(
        "#[ignore]\n#[test]\nfn before() {}\n"
        "#[cfg_attr(miri, ignore)]\n#[test]\nfn cfg() {}\n"
        "/*\n#[test]\nfn commented() {}\n*/\n"
        '#[test]\n#[ignore = "slow"]\nfn after() {}\n'
        "mod m {\n    #[test]\n    fn plain() {}\n    #[tokio::test]\n    async fn tok() {}\n}\n"
    )
    assert coverage.rust_tests(tmp_path) == {"plain", "tok", "m::plain", "m::tok"}


def test_a_deferred_test_whose_name_another_shares_counts_as_deferred(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Two Python tests of one domain with one bare name: a 'deferred rasl-<crate>:' line moves
    the one it names, and only the other is missing."""
    tests = tmp_path / "tests" / "config"
    tests.mkdir(parents=True)
    (tests / "test_a.py").write_text("class TestOne:\n    def test_same(self):\n        pass\n")
    (tests / "test_b.py").write_text("class TestTwo:\n    def test_same(self):\n        pass\n")
    (tmp_path / "v2" / "rasl-config" / "src").mkdir(parents=True)
    test_map = tmp_path / "v2" / "parity" / "test-map"
    test_map.mkdir(parents=True)
    (test_map / "x.exemptions.txt").write_text(
        "tests/config/test_a.py::TestOne::test_same  deferred rasl-config: not yet (bead rasl-xxx)\n"
    )
    monkeypatch.chdir(tmp_path)
    config = coverage.survey()["config"]
    assert config.deferred == {"tests/config/test_a.py::TestOne::test_same": "rasl-config"}
    assert config.missing == ["tests/config/test_b.py::TestTwo::test_same"]
