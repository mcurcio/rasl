"""The node-name pattern and the path separator have two homes each, one per language: kept
equal by this test (rasl-e1a.4).

``rasl.config.structure.ID_PATTERN`` is what a graph line may write as a node id or port;
the web editor's ``REF`` (``js/packages/web/src/model.ts``) parses a port reference with
its own copy of it.
"""

from __future__ import annotations

import re
from pathlib import Path

from rasl.config.structure import ID_PATTERN, PATH_SEPARATOR, WRITTEN_ID

MODEL_TS = Path(__file__).resolve().parents[2] / "js" / "packages" / "web" / "src" / "model.ts"


def test_the_web_editors_node_name_pattern_is_the_config_languages() -> None:
    text = MODEL_TS.read_text()
    found = re.search(r"^const REF = /\^\((?P<node>[^()]+)\)", text, re.MULTILINE)
    assert found is not None, f"no `const REF = /^(<node name>)...` in {MODEL_TS}"
    assert found.group("node") == ID_PATTERN
    # its port names too
    assert f"\\.({ID_PATTERN})" in text


def test_the_web_editors_path_separator_is_the_config_languages() -> None:
    found = re.search(
        r'^(?:export )?const PATH_SEPARATOR = "(?P<separator>[^"]+)";', MODEL_TS.read_text(), re.MULTILINE
    )
    assert found is not None, f'no `const PATH_SEPARATOR = "...";` in {MODEL_TS}'
    assert found.group("separator") == PATH_SEPARATOR


def test_a_written_id_never_holds_the_path_separator() -> None:
    assert WRITTEN_ID.match("left_1")
    assert not WRITTEN_ID.match(f"left{PATH_SEPARATOR}smooth")
    assert not WRITTEN_ID.match("left\n")
