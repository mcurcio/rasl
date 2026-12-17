"""Unit tests for the configuration loader."""

import pytest
from pydantic import BaseModel, ConfigDict, Field

from rasl.config.build import parse_config
from rasl.config.document import ConfigError
from rasl.graph import ConnectProblem
from rasl.graph.node import (
    BaseNode,
    SinkNodeConfig,
    TickContext,
    TransformNodeConfig,
    node,
    pull_rate,
)
from rasl.graph.ports import InputPortSpec, PortGroup
from rasl.signal import MatrixPayload


@pytest.fixture(autouse=True)
def setup_nodes():
    """Ensure nodes are registered before tests."""
    # Import nodes to trigger registration (don't reset registry)
    import rasl.nodes  # noqa: F401
    from rasl.graph.node import ensure_nodes_loaded

    ensure_nodes_loaded()
    yield


class TestParseConfig:
    """Tests for parse_config function."""

    def test_parse_simple_sine_source(self):
        """Test parsing a simple SineSource node."""
        config = """
        graph {
            node SineSource sine {
                output_channels 512;
                frequency_hz 2.0;
                fps 30;
            }
        }
        """
        plan = parse_config(config)

        assert len(plan.nodes) == 1
        assert "sine" in plan.nodes
        node = plan.nodes["sine"]
        assert node.id == "sine"
        assert node._channels == 512
        assert node._frequency_hz == 2.0
        assert node._fps == 30

    def test_parse_sine_source_with_defaults(self):
        """Test that SineSource uses default values."""
        config = """
        graph {
            node SineSource sine {
            }
        }
        """
        plan = parse_config(config)
        node = plan.nodes["sine"]
        assert node._channels == 512  # default
        assert node._frequency_hz == 1.0  # default
        assert node._amplitude == 0.5  # default
        assert node._offset == 0.5  # default

    def test_parse_console_sink(self):
        """Test parsing a ConsoleSink node."""
        config = """
        graph {
            node ConsoleSink console {
                input_port dmx;
                max_channels 24;
                as_bytes true;
            }
        }
        """
        plan = parse_config(config)

        assert "console" in plan.nodes
        node = plan.nodes["console"]
        assert node._input_port == "dmx"
        assert node._max_channels == 24
        assert node._as_bytes is True

    def test_parse_sacn_universe_requires_a_universe(self):
        """SacnUniverse has no default universe."""
        config = """
        graph {
            node SacnUniverse u {
                channels 3;
            }
        }
        """
        with pytest.raises(ConfigError, match="universe"):
            parse_config(config)

    def test_parse_connections(self):
        """Test parsing edge connections (inside node blocks)."""
        config = """
        graph {
            node SineSource sine {
                output_channels 512;
            }
            node ConsoleSink console {
                input_port dmx;
                connect sine dmx;
            }
        }
        """
        plan = parse_config(config)

        assert len(plan.adjacency["sine"]) == 1
        edge = plan.adjacency["sine"][0]
        assert edge.source == "sine"
        assert edge.source_port == "dmx"
        assert edge.target == "console"
        assert edge.target_port == "dmx"

    def test_parse_unknown_node_type_raises(self):
        """Test that unknown node type raises ConfigError."""
        config = """
        graph {
            node UnknownType foo {
            }
        }
        """
        with pytest.raises(ConfigError, match="Unknown node type"):
            parse_config(config)

    def test_parse_no_rasl_block_raises(self):
        """Test that missing rasl block raises ConfigError."""
        config = """
        other {
            node SineSource sine {}
        }
        """
        with pytest.raises(ConfigError, match="No 'graph' block"):
            parse_config(config)

    def test_errors_are_placed_in_the_config(self):
        """A loader error names the place and shows the source line."""
        config = "graph {\n    node NonExistentNode test {}\n}\n"
        with pytest.raises(ConfigError) as exc_info:
            parse_config(config)

        error = exc_info.value
        assert error.message == "Unknown node type 'NonExistentNode'"
        assert error.line == 2
        assert str(error) == (
            "config:2:5: rasl/unknown-node: Unknown node type 'NonExistentNode'\n"
            "    node NonExistentNode test {}\n"
            "    ^^^^"
        )

    def test_invalid_field_is_placed_on_its_directive(self):
        config = (
            "graph {\n    node SineSource sine {\n        fps 30;\n        output_channels many;\n    }\n}\n"
        )
        with pytest.raises(ConfigError, match="Invalid config for node 'sine'") as exc_info:
            parse_config(config)

        assert exc_info.value.line == 4
        assert [d.code for d in exc_info.value.diagnostics] == ["rasl/invalid-node"]

    def test_parse_invalid_config_field_raises(self):
        """Test that invalid config field raises ConfigError."""
        config = """
        graph {
            node SineSource sine {
                frequency_hz 999;
            }
        }
        """
        # frequency_hz max is 100.0
        with pytest.raises(ConfigError, match="frequency_hz"):
            parse_config(config)

    def test_parse_with_metadata(self):
        """Test parsing node with metadata."""
        config = """
        graph {
            node SineSource sine {
                metadata "colorSpace=rgb";
            }
        }
        """
        plan = parse_config(config)
        node = plan.nodes["sine"]
        assert node._metadata == {"colorSpace": "rgb"}

    def test_parse_legacy_type_syntax(self):
        """Test parsing with legacy 'type' directive syntax."""
        config = """
        graph {
            node sine {
                type SineSource;
                output_channels 256;
            }
        }
        """
        plan = parse_config(config)
        assert "sine" in plan.nodes
        assert plan.nodes["sine"]._channels == 256

    def test_parse_node_aliases(self):
        """Test that node type aliases work."""
        config = """
        graph {
            node SineSourceNode sine {
                output_channels 128;
            }
        }
        """
        plan = parse_config(config)
        assert "sine" in plan.nodes


class TestDefaultPorts:
    """Tests for default port resolution in connect blocks."""

    def test_default_input_port(self):
        """Test that single input port is used as default."""
        config = """
        graph {
            node SineSource sine {}
            node ConsoleSink console {
                input_port dmx;
                connect sine;
            }
        }
        """
        plan = parse_config(config)
        edge = plan.adjacency["sine"][0]
        assert edge.target_port == "dmx"  # ConsoleSink has single input

    def test_nested_connect_uses_current_node_as_target(self):
        """Test that nested connect with single arg targets current node."""
        config = """
        graph {
            node SineSource sine {}
            node ConsoleSink console {
                input_port dmx;
                connect sine;
            }
        }
        """
        plan = parse_config(config)
        edge = plan.adjacency["sine"][0]
        assert edge.target == "console"
        assert edge.target_port == "dmx"  # ConsoleSink has single input


class TestValuesAfterTheNodeName:
    """Values on a node's own line belong to the node type (Config.from_positional)."""

    def test_a_node_type_that_takes_none_refuses_them(self):
        with pytest.raises(ConfigError, match="this node type takes no values after its name") as caught:
            parse_config("graph {\n    node Smooth soft extra { }\n}\n")
        assert caught.value.line == 2

    def test_color_takes_its_model(self):
        plan = parse_config("graph {\n    node Color c oklch { }\n}\n")
        assert plan.nodes["c"]._model == "oklch"

    def test_color_refuses_a_second_value(self):
        with pytest.raises(ConfigError, match="a Color node takes one value after its name"):
            parse_config("graph {\n    node Color c oklch extra { }\n}\n")

    def test_cron_takes_one_to_five_fields(self):
        parse_config("graph {\n    node cron every * * * * *;\n}\n")
        with pytest.raises(ConfigError, match="cron node supports 1-5 fields, got 6"):
            parse_config("graph {\n    node cron every * * * * * *;\n}\n")
        # With no fields on the line, the schedule comes from the block
        plan = parse_config('graph {\n    node cron every { schedule "*/5 * * * *"; }\n}\n')
        assert "every" in plan.nodes


class _Zone(BaseModel):
    """One repeated block of _ZonesNode."""

    model_config = ConfigDict(extra="forbid")
    id: int
    size: int = 1


@node("TestZones")
class _ZonesNode(BaseNode):
    """A node whose ``zone`` blocks fill a list field; never runs."""

    class Config(TransformNodeConfig):
        """Configuration for _ZonesNode."""

        zones: list[_Zone] = Field(default_factory=list, alias="zone")

    def __init__(self, config: Config) -> None:
        super().__init__(config)
        self.zones = config.zones

    async def pull(self, tick: TickContext) -> None:
        """Do nothing."""


class TestRepeatedBlocks:
    def test_one_block_fills_a_list_field_like_several_do(self):
        one = parse_config("graph {\n    node TestZones s { zone { id 1; size 10; } }\n}\n")
        two = parse_config("graph {\n    node TestZones s { zone { id 1; size 10; } zone { id 2; } }\n}\n")
        assert [(z.id, z.size) for z in one.nodes["s"].zones] == [(1, 10)]
        assert [(z.id, z.size) for z in two.nodes["s"].zones] == [(1, 10), (2, 1)]


class _RateConfig(SinkNodeConfig):
    """A sink whose rate is a setting, as a plugin's might be."""

    hz: float = 1.0


@node("TestSettableRateSink")
class _SettableRateSink(BaseNode):
    """Pulled at its ``hz`` setting, which nothing stops from being 0."""

    Config = _RateConfig
    inputs = PortGroup.inputs(input=InputPortSpec(MatrixPayload))

    def __init__(self, config: _RateConfig) -> None:
        super().__init__(config)
        self._hz = config.hz

    @pull_rate(lambda self: self._hz)
    async def pull(self, tick: TickContext) -> None:
        """Do nothing."""


class TestPullRates:
    @pytest.mark.parametrize("hz", ["0", "-1", "inf"])
    def test_a_bad_rate_from_settings_is_a_located_config_error(self, hz: str) -> None:
        with pytest.raises(ConfigError, match="rasl/rate: Node 'sink' declares a pull rate") as caught:
            parse_config(f"graph {{\n    node TestSettableRateSink sink {{ hz {hz}; }}\n}}\n")
        assert caught.value.line == 2

    def test_a_good_rate_loads(self) -> None:
        parse_config("graph {\n    node TestSettableRateSink sink { hz 30; }\n}\n")


class TestMetadata:
    @staticmethod
    def _md(body: str) -> dict:
        plan = parse_config(f"graph {{\n    node ConsoleSink c {{ fps 1; {body} }}\n}}\n")
        return dict(plan.nodes["c"]._metadata)

    def test_the_block_form(self) -> None:
        assert self._md('metadata { room den; zone "2"; }') == {"room": "den", "zone": "2"}

    def test_the_string_form_still_works(self) -> None:
        assert self._md('metadata "room=den" "zone=2";') == {"room": "den", "zone": "2"}

    def test_both_forms_merge(self) -> None:
        assert self._md('metadata "room=den"; metadata { zone 2; }') == {"room": "den", "zone": "2"}

    @pytest.mark.parametrize(
        ("body", "message"),
        [
            ('metadata "room=den"; metadata { room hall; }', "metadata key 'room' is given twice"),
            ("metadata { room den hall; }", "metadata entry 'room' takes exactly one value"),
            ("metadata { room; }", "metadata entry 'room' takes exactly one value"),
            ("metadata { room { name den; } }", "metadata entry 'room' takes exactly one value"),
            ("metadata x { room den; }", "a metadata block takes no values on its own line"),
        ],
    )
    def test_a_bad_entry_is_a_located_error(self, body: str, message: str) -> None:
        with pytest.raises(ConfigError, match=message) as caught:
            self._md(body)
        assert caught.value.line == 2


class TestRunningGraph:
    """rasl-e1a.1: every unnamed top-level graph block is part of the one running graph."""

    def test_two_graph_blocks_run_as_one_graph(self) -> None:
        plan = parse_config("graph { node Waveform a; }\ngraph { node ConsoleSink s { connect a; } }\n")
        assert set(plan.nodes) == {"a", "s"}
        assert [edge.target for edge in plan.adjacency["a"]] == ["s"]

    def test_a_graph_block_in_an_included_file_joins_the_running_graph(self, tmp_path) -> None:
        from rasl.config.build import load_config

        (tmp_path / "more.conf").write_text("graph { node ConsoleSink s { connect a; } }\n")
        root = tmp_path / "rasl.conf"
        root.write_text('graph { node Waveform a; }\n@include "more.conf";\n')
        plan = load_config(root)
        assert set(plan.nodes) == {"a", "s"}
        assert [edge.target for edge in plan.adjacency["a"]] == ["s"]

    def test_an_id_in_two_blocks_is_an_error_naming_both_places(self, tmp_path) -> None:
        from rasl.config.build import load_config

        (tmp_path / "more.conf").write_text("# more\ngraph {\n    node Waveform a;\n}\n")
        root = tmp_path / "rasl.conf"
        root.write_text('graph {\n    node Waveform a;\n}\n@include "more.conf";\n')
        with pytest.raises(ConfigError) as caught:
            load_config(root)
        error = caught.value
        assert [d.code for d in error.diagnostics] == ["rasl/duplicate-id"]
        assert error.message == f"Node id 'a' is also written at {root}:2"
        assert str(error).startswith(f"{tmp_path / 'more.conf'}:3:")

    def test_an_id_written_twice_in_one_block_is_placed_on_the_second(self) -> None:
        with pytest.raises(ConfigError) as caught:
            parse_config("graph {\n    node Waveform a;\n    node ConsoleSink a;\n}\n")
        error = caught.value
        assert [d.code for d in error.diagnostics] == ["rasl/duplicate-id"]
        assert (error.line, error.message) == (3, "Node id 'a' is also written at config:2")

    def test_an_unknown_directive_in_a_graph_block_is_an_error(self) -> None:
        with pytest.raises(ConfigError) as caught:
            parse_config("graph {\n    node Waveform a;\n    subgrph g { node Waveform w; }\n}\n")
        error = caught.value
        assert [d.code for d in error.diagnostics] == ["rasl/unknown-directive"]
        assert error.line == 3
        assert "'subgrph'" in error.message

    def test_a_named_graph_is_a_node_type_not_a_running_graph(self) -> None:
        plan = parse_config(
            "graph Video {\n    node Waveform w;\n    output out w;\n}\ngraph {\n    node Waveform a;\n}\n"
        )
        assert list(plan.nodes) == ["a"]  # a type with no node of it runs nothing


VIDEO_VIEW = """\
graph VideoView {
    param universe receive.universe;
    param smoothing smooth.smooth_period;
    node SacnUniverse receive { universe 1; channels 3; }
    node Smooth smooth { smooth_period 1s; connect receive input; }
    output out smooth;
    output raw receive;
}
graph {
    node VideoView left { universe 7; smoothing 250ms; }
    node ConsoleSink sink { connect left dmx[0~3]; connect left.raw dmx[3~6]; }
}
"""


class TestGraphTypes:
    """A node of a graph type runs as its type's nodes, under path ids (rasl-e1a.2)."""

    def test_the_inner_nodes_run_under_path_ids_and_outputs_read_them(self) -> None:
        plan = parse_config(VIDEO_VIEW)

        assert list(plan.nodes) == ["left/receive", "left/smooth", "sink"]
        edges = [edge for found in plan.adjacency.values() for edge in found]
        into_sink = sorted((edge.source, edge.source_port) for edge in edges if edge.target == "sink")
        assert into_sink == [("left/receive", "dmx"), ("left/smooth", "output")]
        assert [edge.source for edge in edges if edge.target == "left/smooth"] == ["left/receive"]

    def test_settings_replace_the_inner_settings_their_params_name(self) -> None:
        plan = parse_config(VIDEO_VIEW)
        assert plan.nodes["left/receive"]._universe == 7
        assert plan.nodes["left/smooth"]._tau_seconds == pytest.approx(0.25)
        assert plan.nodes["left/smooth"].id == "left/smooth"

    def test_a_node_that_sets_no_param_keeps_the_types_value(self) -> None:
        plan = parse_config(VIDEO_VIEW.replace("{ universe 7; smoothing 250ms; }", "{ universe 7; }"))
        assert plan.nodes["left/smooth"]._tau_seconds == pytest.approx(1.0)

    def test_a_block_setting_given_through_a_param_keeps_its_block(self) -> None:
        """The same block that builds on a plain node builds when a param hands it on."""
        plan = parse_config(
            "graph Split {\n    param ports c.ports;\n    input a;\n"
            "    node Compose c { ports { h; s; l; } connect a h; connect a s; connect a l; }\n    output out c;\n}\n"
            "graph {\n    node Waveform w;\n    node Split s { ports { l; s; h; } connect w; }\n}\n"
        )
        assert plan.nodes["s/c"]._port_names == ["l", "s", "h"]

    def test_a_bad_param_value_is_placed_on_the_nodes_setting_line(self) -> None:
        # Mutation probe (d): applying params after validation would place it elsewhere
        text = VIDEO_VIEW.replace(
            "node VideoView left { universe 7; smoothing 250ms; }",
            "node VideoView left {\n        universe lots;\n        smoothing 250ms;\n    }",
        )
        with pytest.raises(ConfigError) as caught:
            parse_config(text)
        error = caught.value
        assert [d.code for d in error.diagnostics] == ["rasl/invalid-node"]
        assert error.line == 11
        assert "left/receive" in error.message

    def test_an_unknown_output_port_is_placed_on_the_connect_line(self) -> None:
        with pytest.raises(ConfigError) as caught:
            parse_config(VIDEO_VIEW.replace("connect left.raw dmx[3~6];", "connect left.nope dmx[3~6];"))
        error = caught.value
        assert [d.code for d in error.diagnostics] == ["rasl/connect"]
        assert error.line == 11
        assert error.connection is not None and error.connection.problem is ConnectProblem.UNKNOWN_PORT
        assert "has no output port 'nope'" in error.message

    def test_an_inner_connect_problem_is_placed_on_the_owners_line(self) -> None:
        with pytest.raises(ConfigError) as caught:
            parse_config(VIDEO_VIEW.replace("connect receive input;", "connect receive.nope input;"))
        error = caught.value
        assert [d.code for d in error.diagnostics] == ["rasl/connect"]
        assert error.line == 10  # the owner's node line
        assert error.message.startswith("Node 'left/smooth': ")
        assert error.message.endswith("(at config:5)")  # the inner line


BLEND = """\
graph Blend {
    input a;
    input b;
    param amount mix.mix;
    node Math mix { operation lerp; connect a a; connect b b; }
    output out mix;
}
graph Room {
    node Blend left { amount 0.5; }
    output out left;
}
graph {
    node Waveform wave { output_channels 8; }
    node Waveform colour { output_channels 3; }
    node Room room;
    node Blend tint { connect wave[0~6] a; connect colour b { repeat 2; } }
}
"""


def _edges(plan, target: str) -> list[tuple[str, str, str, str | None, str | None, int]]:
    """The edges into ``target``: (source, source port, target port, source rows, target rows, repeat)."""

    def rows(found) -> str | None:
        return None if found is None else f"{found.start}~{'' if found.end is None else found.end}"

    return sorted(
        (
            edge.source,
            edge.source_port,
            edge.target_port,
            rows(edge.source_slice),
            rows(edge.target_slice),
            edge.repeat,
        )
        for edges in plan.adjacency.values()
        for edge in edges
        if edge.target == target
    )


def _error(text: str) -> ConfigError:
    with pytest.raises(ConfigError) as caught:
        parse_config(text)
    return caught.value


class TestTheFullLanguage:
    """Inputs, types inside types, and the checks made per type and per node (rasl-e1a.4)."""

    def test_outside_connects_fill_inputs_with_their_rows_and_the_inner_lines_read_them(self) -> None:
        # Mutation probe (a): without same_as on GraphInputNode's output, tint/a has no count
        plan = parse_config(BLEND)

        assert _edges(plan, "tint/a") == [("wave", "out", "in", "0~6", None, 1)]
        assert _edges(plan, "tint/b") == [("colour", "out", "in", None, None, 2)]
        assert _edges(plan, "tint/mix") == [
            ("tint/a", "out", "a", None, None, 1),
            ("tint/b", "out", "b", None, None, 1),
        ]
        assert plan.input_counts[("tint/a", "in")] == 6
        assert plan.input_counts[("tint/b", "in")] == 6
        assert plan.output_counts[("tint/a", "out")] == 6

    def test_a_connect_that_names_no_input_fills_the_first(self) -> None:
        plan = parse_config(
            BLEND.replace("{ connect wave[0~6] a; connect colour b { repeat 2; } }", "{ connect wave; }")
        )
        assert _edges(plan, "tint/a") == [("wave", "out", "in", None, None, 1)]
        assert _edges(plan, "tint/b") == []

    def test_path_ids_reach_three_levels(self) -> None:
        plan = parse_config(BLEND)
        assert {"room/left/a", "room/left/b", "room/left/mix"} <= set(plan.nodes)
        assert plan.nodes["room/left/mix"]._mix == 0.5
        # Room fills no input of left: the lines that read them stay unconnected
        assert _edges(plan, "room/left/mix") == []

    def test_an_unknown_input_is_placed_on_the_outside_connect_line(self) -> None:
        error = _error(BLEND.replace("connect colour b {", "connect colour c {"))
        assert [d.code for d in error.diagnostics] == ["rasl/connect"]
        assert error.line == 16
        assert error.connection is not None and error.connection.problem is ConnectProblem.UNKNOWN_PORT
        assert error.message == "Node 'tint': Blend has no input port 'c'. Available: ['a', 'b']"

    def test_a_slice_out_of_range_through_an_input_is_placed_on_the_outside_connect_line(self) -> None:
        error = _error(BLEND.replace("connect wave[0~6] a;", "connect wave[9~12] a;"))
        assert [d.code for d in error.diagnostics] == ["rasl/connect"]
        assert error.line == 16
        assert error.connection is not None and error.connection.problem is ConnectProblem.SLICE_RANGE

    def test_rows_that_do_not_fit_inside_are_placed_on_the_nodes_line_naming_the_inner_node(self) -> None:
        error = _error(BLEND.replace("connect wave[0~6] a;", "connect wave[0~5] a;"))
        assert [d.code for d in error.diagnostics] == ["rasl/connect"]
        assert error.line == 16  # tint's line: the inner node's problem depends on what tint is given
        assert error.message.startswith("Node 'tint/mix': ")
        assert error.message.endswith("(at config:5)")

    def test_reading_a_node_of_a_type_with_no_outputs_says_so(self) -> None:
        error = _error(
            "graph Dark {\n    node Waveform w;\n}\ngraph {\n    node Dark d;\n    node ConsoleSink s { connect d; }\n}\n"
        )
        assert [d.code for d in error.diagnostics] == ["rasl/connect"]
        assert error.line == 6
        assert error.message == "Node 's': Node 'd' has no output ports: Dark has no 'output' line"

    def test_a_type_that_uses_itself_is_an_error_not_a_recursion(self) -> None:
        # Mutation probe (b): without the cycle check expansion would recurse forever
        error = _error("graph Loop {\n    node Loop inner;\n}\ngraph {\n    node Loop l;\n}\n")
        assert [d.code for d in error.diagnostics] == ["rasl/graph-type-cycle"]
        assert (error.line, error.message) == (1, "graph Loop uses itself: Loop -> Loop")

    def test_a_slash_in_a_written_id_is_an_error(self) -> None:
        error = _error("graph {\n    node Smooth a/b;\n}\n")
        assert [d.code for d in error.diagnostics] == ["rasl/node-id"]
        assert error.line == 2

    def test_a_type_named_like_a_built_in_node_type_names_its_class(self) -> None:
        error = _error(
            "graph Smooth {\n    node Waveform w;\n    output out w;\n}\ngraph {\n    node Smooth s;\n}\n"
        )
        assert [d.code for d in error.diagnostics] == ["rasl/type-name-clash"]
        assert error.line == 1
        assert "rasl.nodes.effects.smooth.SmoothNode" in error.message


COUNT = """\
graph Count {
    input slots;
    node literal table matrix [[1], [0], [0], [0]];
    node SlotSum sums { connect table table; connect slots slots; }
    output out sums;
}
graph Outer {
    input s;
    node Count inner { connect s slots; }
    output out inner;
}
graph {
    node literal meter matrix [[1, 0.125, 0.25]];
    node Count c {
        connect meter slots;
    }
    node ConsoleSink show { fps 1; connect c; }
}
"""


class TestAWidthThroughAGraphTypeInput:
    """An inner port's declared width is checked against what feeds the graph type's input, at load (errata E14)."""

    def test_the_right_width_loads(self) -> None:
        assert parse_config(COUNT).input_counts[("c/sums", "slots")] == 1

    def test_a_wrong_width_is_placed_on_the_outside_connect_line(self) -> None:
        # Mutation probe: without the width check after the counts, the config loads and SlotSum refuses every frame
        error = _error(COUNT.replace("[[1, 0.125, 0.25]]", "[[1, 0.125]]"))
        assert [d.code for d in error.diagnostics] == ["rasl/connect"]
        assert error.line == 15  # connect meter slots;
        assert error.connection is not None and error.connection.problem is ConnectProblem.COMPONENTS
        assert (error.connection.supplied, error.connection.takes) == (2, 3)
        assert error.message.endswith(
            "meter.out emits 2 columns, passed on by graph input c/slots, but c/sums.slots takes rows of 3"
        )

    def test_through_two_graph_type_inputs_too(self) -> None:
        text = COUNT.replace("[[1, 0.125, 0.25]]", "[[1], [0.125], [0.25]]").replace(
            "node Count c {", "node Outer c {"
        )
        text = text.replace("connect meter slots;", "connect meter s;")
        error = _error(text)
        assert error.line == 15
        assert error.connection is not None and error.connection.problem is ConnectProblem.COMPONENTS
        assert error.message.endswith(
            "meter.out emits 1 columns, passed on by graph inputs c/s -> c/inner/slots, but c/inner/sums.slots takes "
            "rows of 3"
        )
