"""A param that feeds a required inner setting is a required setting of its type (rasl-e1a.13).

One rule (``rasl.config.structure.required_settings``), read by the build, the expansion
and the editor's view of a type.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from rasl.config.build import parse_config
from rasl.config.document import ConfigError, parse_document
from rasl.config.expand import expand, expand_type
from rasl.config.structure import read_graph_lines, required_settings
from rasl.config.view import describe_config

GATE = """\
graph Gate {
    input a;
    param lvl th.level;
    param how th.measure;
    param after th.below_for;
    node Threshold th { below_for 2s; connect a; }
    output out th;
}
graph {
    node Waveform w;
    node Gate g { lvl 0.5; connect w; }
}
"""

# Gate inside a type: Door's own param reaches Gate's required setting through Gate's param.
DOOR = GATE.replace(
    "graph {\n",
    "graph Door {\n"
    "    input a;\n"
    "    param level inner.lvl;\n"
    "    node Gate inner { connect a; }\n"
    "    output out inner;\n"
    "}\n"
    "graph {\n",
).replace("node Gate g { lvl 0.5; connect w; }", "node Door d { level 0.25; connect w; }")


def _lines(text: str):
    return read_graph_lines(parse_document(text))


def _error(text: str) -> ConfigError:
    with pytest.raises(ConfigError) as caught:
        parse_config(text)
    return caught.value


class TestTheRule:
    def test_a_param_feeding_a_required_inner_setting_the_graph_leaves_empty_is_required(self) -> None:
        """(1) level is required by Threshold and th gives it none."""
        lines = _lines(GATE)
        assert required_settings("Gate", lines.types) == {"lvl"}

    def test_a_param_feeding_an_optional_or_given_setting_stays_optional(self) -> None:
        """(5) measure has a default; below_for is required by no one and th writes it anyway."""
        lines = _lines(GATE.replace("node Threshold th {", "node Threshold th { level 0.4;"))
        assert required_settings("Gate", lines.types) == frozenset()

    def test_a_value_written_after_the_inner_nodes_id_counts_as_given(self) -> None:
        lines = _lines(
            "graph Tint { param model c.model; node Color c oklch; output out c; }\ngraph { node Tint t; }\n"
        )
        assert required_settings("Tint", lines.types) == frozenset()

    def test_through_a_type_inside_a_type_the_inner_types_required_param_counts(self) -> None:
        lines = _lines(DOOR)
        assert required_settings("Door", lines.types) == {"level"}
        given = _lines(
            DOOR.replace("node Gate inner { connect a; }", "node Gate inner { lvl 0.1; connect a; }")
        )
        assert required_settings("Door", given.types) == frozenset()

    def test_a_param_whose_second_target_feeds_a_required_setting_is_required(self) -> None:
        """J10: required when any target feeds a required inner setting its node leaves empty."""
        # Mutation probe: checking targets[0] only (an optional Waveform fps) makes it optional
        lines = _lines(
            "graph Both {\n"
            "    param lvl w.fps th.level;\n"
            "    node Waveform w;\n"
            "    node Threshold th;\n"
            "    output out th;\n"
            "}\n"
            "graph { node Both b { lvl 0.5; } }\n"
        )
        assert required_settings("Both", lines.types) == {"lvl"}

    def test_a_registered_types_required_settings_are_its_configs_but_its_id(self) -> None:
        assert required_settings("Threshold", {}) == {"level"}
        assert required_settings("Waveform", {}) == frozenset()


class TestTheBuild:
    def test_a_node_that_gives_the_required_setting_builds(self) -> None:
        plan = parse_config(GATE)
        assert "g/th" in plan.nodes

    def test_a_node_that_omits_it_is_refused_on_its_own_line_naming_the_types_setting(self) -> None:
        """(4) The error names the type's setting, not the inner field."""
        error = _error(GATE.replace("node Gate g { lvl 0.5; connect w; }", "node Gate g { connect w; }"))
        [diagnostic] = error.diagnostics
        assert diagnostic.code == "rasl/invalid-node"
        assert diagnostic.place.span.start.line + 1 == 11
        assert diagnostic.message == "Node 'g' of type Gate is missing required setting 'lvl'"

    def test_an_optional_param_may_be_left_out(self) -> None:
        """(5) Neither how nor after is written on g."""
        assert "g/th" in parse_config(GATE).nodes

    def test_through_a_type_inside_a_type(self) -> None:
        assert "d/inner/th" in parse_config(DOOR).nodes
        error = _error(DOOR.replace("node Door d { level 0.25; connect w; }", "node Door d { connect w; }"))
        assert [d.message for d in error.diagnostics] == [
            "Node 'd' of type Door is missing required setting 'level'"
        ]

    def test_a_type_inside_a_type_left_without_it_is_refused_in_the_types_graph(self) -> None:
        text = DOOR.replace("    param level inner.lvl;\n", "").replace(
            "{ level 0.25; connect w; }", "{ connect w; }"
        )
        lines = _lines(text)
        door = expand_type(lines, lines.types["Door"])
        assert [p.message for p in door.problems] == [
            "Node 'inner' of type Gate is missing required setting 'lvl'"
        ]
        with pytest.raises(
            ConfigError, match="Node 'd/inner' of type Gate is missing required setting 'lvl'"
        ):
            expand(lines)

    def test_a_fan_out_param_left_out_is_reported_once_and_its_types_view_has_no_problem(self) -> None:
        """J10: every target of a missing fan-out param is passed on as given, in the build and the type's view."""
        # Mutation probe: passing only targets[0] on reports y's Gate again (build) or in the type's view
        text = GATE.replace(
            "graph {\n",
            "graph Pair {\n"
            "    input a;\n"
            "    param lvl x.lvl y.lvl;\n"
            "    node Gate x { connect a; }\n"
            "    node Gate y { connect a; }\n"
            "    output out x;\n"
            "}\n"
            "graph {\n",
        ).replace("node Gate g { lvl 0.5; connect w; }", "node Pair p { connect w; }")
        error = _error(text)
        assert [d.message for d in error.diagnostics] == [
            "Node 'p' of type Pair is missing required setting 'lvl'"
        ]
        lines = _lines(text)
        assert expand_type(lines, lines.types["Pair"]).problems == ()


class TestTheView:
    def test_the_types_view_and_its_inner_node_report_no_error_for_a_setting_a_param_gives(
        self, tmp_path: Path
    ) -> None:
        """(2) th has no level of its own: lvl gives it."""
        path = tmp_path / "rasl.conf"
        path.write_text(GATE)
        view = describe_config(path)
        assert view.error is None
        (gate,) = view.graph_types
        assert gate.error is None
        assert [(node.id, node.error) for node in gate.nodes] == [("th", None)]

    def test_each_param_says_whether_it_is_required(self, tmp_path: Path) -> None:
        """(3) and (5)."""
        path = tmp_path / "rasl.conf"
        path.write_text(GATE)
        (gate,) = describe_config(path).graph_types
        assert [(p.name, p.required) for p in gate.params] == [
            ("lvl", True),
            ("how", False),
            ("after", False),
        ]

    def test_through_a_type_inside_a_type(self, tmp_path: Path) -> None:
        path = tmp_path / "rasl.conf"
        path.write_text(DOOR)
        view = describe_config(path)
        assert view.error is None
        gate, door = view.graph_types
        assert (gate.error, door.error) == (None, None)
        assert [(node.id, node.error) for node in door.nodes] == [("inner", None)]
        assert [(p.name, p.required) for p in door.params] == [("level", True)]

    def test_an_inner_field_no_param_gives_is_still_an_error(self, tmp_path: Path) -> None:
        path = tmp_path / "rasl.conf"
        path.write_text(GATE.replace("    param lvl th.level;\n", "").replace("lvl 0.5; ", ""))
        (gate,) = describe_config(path).graph_types
        assert gate.error is not None and "level: Field required" in gate.error

    def test_a_node_missing_a_required_setting_keeps_the_rest_of_the_graph_in_view(
        self, tmp_path: Path
    ) -> None:
        """The view shows every node and type, with the error on the node that omits it."""
        path = tmp_path / "rasl.conf"
        path.write_text(GATE.replace("node Gate g { lvl 0.5; connect w; }", "node Gate g { connect w; }"))
        view = describe_config(path)
        assert [(node.id, node.error) for node in view.nodes] == [
            ("w", None),
            ("g", "Node 'g' of type Gate is missing required setting 'lvl'"),
        ]
        assert [t.name for t in view.graph_types] == ["Gate"]
        assert view.error is not None
        assert [d.message for d in view.error.diagnostics] == [
            "Node 'g' of type Gate is missing required setting 'lvl'"
        ]

    def test_an_inner_nodes_other_error_is_named_without_the_setting_a_param_gives(
        self, tmp_path: Path
    ) -> None:
        path = tmp_path / "rasl.conf"
        path.write_text(GATE.replace("node Threshold th {", "node Threshold th { measure bogus;"))
        (gate,) = describe_config(path).graph_types
        assert gate.error is not None and "measure: Input should be" in gate.error
        assert "level" not in gate.error


class TestDeepNesting:
    def test_each_types_required_settings_are_worked_out_once_per_call(
        self, monkeypatch: pytest.MonkeyPatch
    ) -> None:
        """No cap on nesting (owner, 2026-11-30): the rule's cost grows with the number of
        types, not with the number of paths through them."""
        from rasl.config import structure

        depth, width = 8, 4
        params = "".join(f"param p{i} th.level; " for i in range(width))
        text = f"graph L0 {{ input a; {params}node Threshold th {{ connect a; }} output out th; }}\n"
        for level in range(1, depth + 1):
            params = "".join(f"param p{i} n.p{i}; " for i in range(width))
            text += (
                f"graph L{level} {{ input a; {params}node L{level - 1} n {{ connect a; }} output out n; }}\n"
            )
        text += "graph { node Waveform w; }\n"
        lines = _lines(text)
        calls = 0
        real = structure.written_settings

        def counted(line):  # type: ignore[no-untyped-def]
            nonlocal calls
            calls += 1
            return real(line)

        monkeypatch.setattr(structure, "written_settings", counted)
        assert required_settings(f"L{depth}", lines.types) == {f"p{i}" for i in range(width)}
        assert calls <= (depth + 1) * width
