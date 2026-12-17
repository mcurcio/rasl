"""Unit tests for the graph builder and execution plan."""

import warnings

import pytest

from rasl.color import RgbColorPayload
from rasl.graph import CycleWarning, Edge, ExecutionPlan, GraphBuilder
from rasl.graph.node import BaseNode, NodeContext, TransformNodeConfig
from rasl.graph.node import node as register_node
from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
from rasl.signal import Frame, MatrixPayload


class MockSourceNode:
    """Mock source node for testing."""

    # Source: no inputs, single output
    outputs = PortGroup.outputs(output=OutputPortSpec(MatrixPayload, count=4))

    def __init__(self, node_id: str) -> None:
        """Initialize mock source node."""
        self.id = node_id

    async def start(self, ctx: NodeContext) -> None:
        """Start the node."""
        pass

    async def handle(self, port: str, frame: Frame, ctx: NodeContext) -> None:
        """Handle incoming frames."""
        pass

    async def stop(self, ctx: NodeContext) -> None:
        """Stop the node."""
        pass


class MockTransformNode:
    """Mock transform node for testing."""

    inputs = PortGroup.inputs(input=InputPortSpec(MatrixPayload))
    outputs = PortGroup.outputs(output=OutputPortSpec(MatrixPayload, count=4))

    def __init__(self, node_id: str) -> None:
        """Initialize mock transform node."""
        self.id = node_id

    async def start(self, ctx: NodeContext) -> None:
        """Start the node."""
        pass

    async def handle(self, port: str, frame: Frame, ctx: NodeContext) -> None:
        """Handle incoming frames."""
        pass

    async def stop(self, ctx: NodeContext) -> None:
        """Stop the node."""
        pass


class MockSinkNode:
    """Mock sink node for testing."""

    inputs = PortGroup.inputs(input=InputPortSpec(MatrixPayload))
    # Sink: no outputs

    def __init__(self, node_id: str) -> None:
        """Initialize mock sink node."""
        self.id = node_id

    async def start(self, ctx: NodeContext) -> None:
        """Start the node."""
        pass

    async def handle(self, port: str, frame: Frame, ctx: NodeContext) -> None:
        """Handle incoming frames."""
        pass

    async def stop(self, ctx: NodeContext) -> None:
        """Stop the node."""
        pass


class TestEdge:
    """Tests for the Edge dataclass."""

    def test_edge_creation(self) -> None:
        """Test edge creation with all fields."""
        edge = Edge(
            source="node1",
            source_port="output",
            target="node2",
            target_port="input",
        )

        assert edge.source == "node1"
        assert edge.source_port == "output"
        assert edge.target == "node2"
        assert edge.target_port == "input"

    def test_edge_is_frozen(self) -> None:
        """Test that edges are immutable."""
        edge = Edge("a", "out", "b", "in")

        with pytest.raises(AttributeError):
            edge.source = "c"  # type: ignore[misc]


class TestGraphBuilder:
    """Tests for the GraphBuilder class."""

    def test_add_node(self) -> None:
        """Test adding a node to the builder."""
        builder = GraphBuilder()
        node = MockSourceNode("source1")

        builder.add_node(node)

        assert "source1" in builder.nodes
        assert builder.nodes["source1"] is node

    def test_add_duplicate_node_raises(self) -> None:
        """Test that adding duplicate node IDs raises ValueError."""
        builder = GraphBuilder()
        node1 = MockSourceNode("source1")
        node2 = MockSourceNode("source1")

        builder.add_node(node1)

        with pytest.raises(ValueError, match="Duplicate node id"):
            builder.add_node(node2)

    def test_connect_nodes(self) -> None:
        """Test connecting two nodes."""
        builder = GraphBuilder()
        source = MockSourceNode("source")
        sink = MockSinkNode("sink")

        builder.add_node(source)
        builder.add_node(sink)
        builder.connect("source", "output", "sink", "input")

        edges = builder.edges
        assert len(edges) == 1
        assert edges[0].source == "source"
        assert edges[0].target == "sink"

    def test_connect_unknown_source_raises(self) -> None:
        """Test that connecting from unknown source raises KeyError."""
        builder = GraphBuilder()
        sink = MockSinkNode("sink")
        builder.add_node(sink)

        with pytest.raises(KeyError, match="Unknown source node"):
            builder.connect("unknown", "output", "sink", "input")

    def test_connect_unknown_target_raises(self) -> None:
        """Test that connecting to unknown target raises KeyError."""
        builder = GraphBuilder()
        source = MockSourceNode("source")
        builder.add_node(source)

        with pytest.raises(KeyError, match="Unknown target node"):
            builder.connect("source", "output", "unknown", "input")

    def test_build_simple_chain(self) -> None:
        """Test building a simple source -> transform -> sink chain."""
        builder = GraphBuilder()
        source = MockSourceNode("source")
        transform = MockTransformNode("transform")
        sink = MockSinkNode("sink")

        builder.add_node(source)
        builder.add_node(transform)
        builder.add_node(sink)
        builder.connect("source", "output", "transform", "input")
        builder.connect("transform", "output", "sink", "input")

        plan = builder.build()

        assert len(plan.nodes) == 3
        assert plan.topological_order == ("source", "transform", "sink")

    def test_build_fan_out(self) -> None:
        """Test building a graph with fan-out (one source, multiple sinks)."""
        builder = GraphBuilder()
        source = MockSourceNode("source")
        sink1 = MockSinkNode("sink1")
        sink2 = MockSinkNode("sink2")

        builder.add_node(source)
        builder.add_node(sink1)
        builder.add_node(sink2)
        builder.connect("source", "output", "sink1", "input")
        builder.connect("source", "output", "sink2", "input")

        plan = builder.build()

        assert len(plan.nodes) == 3
        # Source must come before sinks
        assert plan.topological_order.index("source") < plan.topological_order.index("sink1")
        assert plan.topological_order.index("source") < plan.topological_order.index("sink2")

    def test_build_with_cycle_raises_when_disallowed(self) -> None:
        """Test that building a graph with a cycle raises ValueError when allow_cycles=False."""
        builder = GraphBuilder()
        node1 = MockTransformNode("node1")
        node2 = MockTransformNode("node2")

        builder.add_node(node1)
        builder.add_node(node2)
        builder.connect("node1", "output", "node2", "input")
        builder.connect("node2", "output", "node1", "input")

        with pytest.raises(ValueError, match="Cycle"):
            builder.build(allow_cycles=False)

    def test_build_with_cycle_warns_by_default(self) -> None:
        """Test that building a graph with a cycle emits warning by default."""
        builder = GraphBuilder()
        node1 = MockTransformNode("node1")
        node2 = MockTransformNode("node2")

        builder.add_node(node1)
        builder.add_node(node2)
        builder.connect("node1", "output", "node2", "input")
        builder.connect("node2", "output", "node1", "input")

        with warnings.catch_warnings(record=True) as w:
            warnings.simplefilter("always")
            plan = builder.build()  # allow_cycles=True by default

            assert len(w) == 1
            assert issubclass(w[0].category, CycleWarning)
            assert "Cycle" in str(w[0].message)

        # Plan is still built successfully
        assert plan is not None
        assert len(plan.nodes) == 2
        assert len(plan.topological_order) == 2

    def test_build_with_self_loop_warns(self) -> None:
        """Test that a self-loop is detected and warned about."""
        builder = GraphBuilder()
        node = MockTransformNode("node")

        builder.add_node(node)
        builder.connect("node", "output", "node", "input")

        with warnings.catch_warnings(record=True) as w:
            warnings.simplefilter("always")
            plan = builder.build()

            assert len(w) == 1
            assert issubclass(w[0].category, CycleWarning)

        assert plan is not None

    def test_build_adjacency(self) -> None:
        """Test that adjacency map is correctly built."""
        builder = GraphBuilder()
        source = MockSourceNode("source")
        sink = MockSinkNode("sink")

        builder.add_node(source)
        builder.add_node(sink)
        builder.connect("source", "output", "sink", "input")

        plan = builder.build()

        assert len(plan.adjacency["source"]) == 1
        assert plan.adjacency["source"][0].target == "sink"
        assert len(plan.adjacency["sink"]) == 0


class TestExecutionPlan:
    """Tests for the ExecutionPlan dataclass."""

    def test_execution_plan_structure(self) -> None:
        """Test execution plan has correct structure."""
        builder = GraphBuilder()
        source = MockSourceNode("source")
        sink = MockSinkNode("sink")

        builder.add_node(source)
        builder.add_node(sink)
        builder.connect("source", "output", "sink", "input")

        plan = builder.build()

        assert isinstance(plan, ExecutionPlan)
        assert isinstance(plan.nodes, dict)
        assert isinstance(plan.adjacency, dict)
        assert isinstance(plan.topological_order, tuple)


class _Ported:
    """A node with one output and one input port, of the given specs."""

    def __init__(
        self, node_id: str, *, out: OutputPortSpec | None = None, inp: InputPortSpec | None = None
    ) -> None:
        self.id = node_id
        self.outputs = PortGroup.outputs(out=out or OutputPortSpec(MatrixPayload))
        self.inputs = PortGroup.inputs(**{"in": inp or InputPortSpec(MatrixPayload)})

    async def start(self, ctx: NodeContext) -> None:
        pass

    async def handle(self, port: str, frame: Frame, ctx: NodeContext) -> None:
        pass

    async def stop(self, ctx: NodeContext) -> None:
        pass


class TestConnectValidation:
    """What GraphBuilder.connect refuses (owner, 2026-11-14: slices out of
    range and unknown type names are load errors; 2026-11-16: duplicate edges,
    overlapping destinations and fixed-count mismatches too)."""

    @staticmethod
    def _builder(source: _Ported, target: _Ported) -> GraphBuilder:
        builder = GraphBuilder()
        builder.add_node(source)
        builder.add_node(target)
        return builder

    @pytest.mark.parametrize(
        ("source_slice", "target_slice", "port"),
        [
            ((600, 900), None, "a.out"),  # wholly past the end
            ((500, 520), None, "a.out"),  # ends past the end
            ((512, None), None, "a.out"),  # starts at the end: nothing left
            (None, (2, 4), "b.in"),
            (None, (3, None), "b.in"),
        ],
    )
    def test_a_slice_past_the_end_of_a_fixed_port_is_refused(self, source_slice, target_slice, port) -> None:
        from rasl.graph import Slice

        builder = self._builder(
            _Ported("a", out=OutputPortSpec(MatrixPayload, count=512)),
            _Ported("b", inp=InputPortSpec(MatrixPayload, count=3)),
        )
        with pytest.raises(ValueError, match=rf"out of range for port {port}, which has \d+ elements"):
            builder.connect(
                "a",
                "out",
                "b",
                "in",
                Slice(*source_slice) if source_slice else None,
                Slice(*target_slice) if target_slice else None,
            )
        assert builder.edges == []

    def test_a_slice_past_the_upper_bound_of_a_variable_port_is_refused(self) -> None:
        from rasl.graph import Slice

        builder = self._builder(_Ported("a"), _Ported("b", inp=InputPortSpec(MatrixPayload, count=(1, 10))))
        with pytest.raises(ValueError, match="b.in, which has at most 10 elements"):
            builder.connect("a", "out", "b", "in", None, Slice(8, 12))

    def test_slices_inside_their_ports_connect(self) -> None:
        from rasl.graph import Slice

        builder = self._builder(
            _Ported("a", out=OutputPortSpec(MatrixPayload, count=512)),
            _Ported("b", inp=InputPortSpec(MatrixPayload, count=3)),
        )
        builder.connect("a", "out", "b", "in", Slice(509, 512), Slice(0, 3))
        assert len(builder.edges) == 1

        builder = self._builder(
            _Ported("a", out=OutputPortSpec(MatrixPayload, count=512)),
            _Ported("b", inp=InputPortSpec(MatrixPayload, count=3)),
        )
        builder.connect("a", "out", "b", "in", Slice(511, None), Slice(2, None))
        assert len(builder.edges) == 1

    def test_a_slice_on_an_unbounded_port_cannot_be_checked(self) -> None:
        from rasl.graph import Slice

        builder = self._builder(_Ported("a"), _Ported("b"))
        builder.connect("a", "out", "b", "in", Slice(600, 900), Slice(0, 300))
        assert len(builder.edges) == 1

    def test_an_input_naming_an_unregistered_type_is_refused(self) -> None:
        builder = self._builder(_Ported("a"), _Ported("b", inp=InputPortSpec(("matrix", "colour"))))
        with pytest.raises(
            TypeError, match=r"Port b\.in names a payload type that is not registered: 'colour'"
        ):
            builder.connect("a", "out", "b", "in")

    def test_an_output_naming_an_unregistered_type_is_refused(self) -> None:
        builder = self._builder(_Ported("a", out=OutputPortSpec("colour")), _Ported("b"))
        with pytest.raises(
            TypeError, match=r"Port a\.out names a payload type that is not registered: 'colour'"
        ):
            builder.connect("a", "out", "b", "in")

    def test_registered_type_names_connect(self) -> None:
        builder = self._builder(
            _Ported("a", out=OutputPortSpec("matrix")), _Ported("b", inp=InputPortSpec("matrix"))
        )
        builder.connect("a", "out", "b", "in")
        assert len(builder.edges) == 1


class TestConnectCountsAndOverlaps:
    """Owner, 2026-11-16: duplicate edges, overlapping destinations and a count
    mismatch between fixed ports are load errors."""

    @staticmethod
    def _builder(*nodes: _Ported) -> GraphBuilder:
        builder = GraphBuilder()
        for node in nodes:
            builder.add_node(node)
        return builder

    def test_a_fixed_output_into_a_fixed_input_of_another_count_is_refused(self) -> None:
        builder = self._builder(
            _Ported("a", out=OutputPortSpec(MatrixPayload, count=512)),
            _Ported("b", inp=InputPortSpec(MatrixPayload, count=3)),
        )
        with pytest.raises(
            ValueError, match=r"Count mismatch: a\.out supplies 512 elements, but b\.in takes 3"
        ):
            builder.connect("a", "out", "b", "in")
        assert builder.edges == []

    def test_slices_of_different_lengths_are_refused(self) -> None:
        from rasl.graph import Slice

        builder = self._builder(_Ported("a"), _Ported("b"))
        with pytest.raises(ValueError, match=r"a\.out\[0~4\] supplies 4 elements, but b\.in\[0~3\] takes 3"):
            builder.connect("a", "out", "b", "in", Slice(0, 4), Slice(0, 3))

    def test_repeat_counts_toward_the_rows_supplied(self) -> None:
        from rasl.graph import Slice

        def nodes() -> GraphBuilder:
            return self._builder(
                _Ported("a", out=OutputPortSpec(MatrixPayload, count=1)),
                _Ported("b", inp=InputPortSpec(MatrixPayload, count=3)),
            )

        builder = nodes()
        builder.connect("a", "out", "b", "in", repeat=3)
        assert len(builder.edges) == 1
        with pytest.raises(
            ValueError, match=r"a\.out supplies 3 elements \(repeated 3 times\), but b\.in\[1~\] takes 2"
        ):
            nodes().connect("a", "out", "b", "in", None, Slice(1, None), repeat=3)

    def test_a_variable_side_is_not_compared(self) -> None:
        builder = self._builder(_Ported("a"), _Ported("b", inp=InputPortSpec(MatrixPayload, count=3)))
        builder.connect("a", "out", "b", "in")
        assert len(builder.edges) == 1

    def test_the_same_edge_twice_is_refused(self) -> None:
        builder = self._builder(_Ported("a"), _Ported("b"))
        builder.connect("a", "out", "b", "in")
        with pytest.raises(ValueError, match=r"Duplicate connection: a\.out is already connected to b\.in"):
            builder.connect("a", "out", "b", "in")
        assert len(builder.edges) == 1

    def test_two_unsliced_edges_into_one_port_overlap(self) -> None:
        builder = self._builder(_Ported("a"), _Ported("c"), _Ported("b"))
        builder.connect("a", "out", "b", "in")
        with pytest.raises(
            ValueError,
            match=r"Overlapping connections into b\.in: c\.out writes rows \[0~\], which a\.out already writes \(rows \[0~\]\)",
        ):
            builder.connect("c", "out", "b", "in")

    def test_overlapping_target_slices_are_refused(self) -> None:
        from rasl.graph import Slice

        builder = self._builder(_Ported("a"), _Ported("c"), _Ported("b"))
        builder.connect("a", "out", "b", "in", None, Slice(0, 50))
        with pytest.raises(
            ValueError, match=r"c\.out writes rows \[40~\], which a\.out already writes \(rows \[0~50\]\)"
        ):
            builder.connect("c", "out", "b", "in", None, Slice(40, None))

    def test_adjacent_target_slices_connect(self) -> None:
        from rasl.graph import Slice

        builder = self._builder(_Ported("a"), _Ported("c"), _Ported("b"))
        builder.connect("a", "out", "b", "in", None, Slice(0, 50))
        builder.connect("c", "out", "b", "in", None, Slice(50, None))
        assert len(builder.edges) == 2

    def test_an_unsliced_fixed_source_ends_where_its_rows_end(self) -> None:
        from rasl.graph import Slice

        builder = self._builder(
            _Ported("a", out=OutputPortSpec(MatrixPayload, count=10)), _Ported("c"), _Ported("b")
        )
        builder.connect("a", "out", "b", "in")
        builder.connect("c", "out", "b", "in", None, Slice(10, None))
        assert len(builder.edges) == 2

    def test_repeat_until_ends_the_rows_written(self) -> None:
        from rasl.graph import Slice

        builder = self._builder(_Ported("a"), _Ported("c"), _Ported("b"))
        builder.connect("a", "out", "b", "in", repeat_until=30)
        with pytest.raises(ValueError, match=r"rows \[29~\], which a\.out already writes \(rows \[0~30\]\)"):
            builder.connect("c", "out", "b", "in", None, Slice(29, None))
        builder.connect("c", "out", "b", "in", None, Slice(30, None))
        assert len(builder.edges) == 2


class TestConnectErrorsNameTheirPorts:
    """Every connect error is a ConnectError with both ends (owner, 2026-11-16: errors
    carry the connect ports), and still the built-in exception it was."""

    def test_a_count_mismatch_carries_both_ends_and_both_counts(self) -> None:
        from rasl.graph import ConnectError, ConnectProblem, Endpoint

        builder = GraphBuilder()
        builder.add_node(_Ported("a", out=OutputPortSpec(MatrixPayload, count=512)))
        builder.add_node(_Ported("b", inp=InputPortSpec(MatrixPayload, count=3)))
        with pytest.raises(ValueError) as caught:
            builder.connect("a", "out", "b", "in")
        error = caught.value
        assert isinstance(error, ConnectError)
        assert error.problem is ConnectProblem.COUNT
        assert (error.source, error.target) == (Endpoint("a", "out"), Endpoint("b", "in"))
        assert (error.supplied, error.takes) == (512, 3)

    def test_an_unknown_node_is_a_key_error_that_prints_plainly(self) -> None:
        from rasl.graph import ConnectError, ConnectProblem

        builder = GraphBuilder()
        builder.add_node(_Ported("b"))
        with pytest.raises(KeyError) as caught:
            builder.connect("a", "out", "b", "in")
        assert isinstance(caught.value, ConnectError)
        assert caught.value.problem is ConnectProblem.UNKNOWN_NODE
        assert str(caught.value) == "Unknown source node 'a'"


class TestMatrixIntoColor:
    """Owner, 2026-11-16: a more general type feeds a port of a more specific type of its
    inheritance chain, retyped (a matrix into a color or a bool port); a component
    mismatch is refused at load when the width is known, or fails on the first frame."""

    @staticmethod
    def _builder(out: OutputPortSpec, inp: InputPortSpec) -> GraphBuilder:
        builder = GraphBuilder()
        builder.add_node(_Ported("a", out=out))
        builder.add_node(_Ported("b", inp=inp))
        return builder

    def test_a_matrix_of_the_colors_width_connects(self) -> None:
        from rasl.color.payloads import HsbkColorPayload

        builder = self._builder(OutputPortSpec(MatrixPayload, components=4), InputPortSpec(HsbkColorPayload))
        builder.connect("a", "out", "b", "in")
        assert len(builder.edges) == 1

    def test_a_known_width_that_differs_is_refused_at_load(self) -> None:
        from rasl.color.payloads import HsbkColorPayload
        from rasl.graph import ConnectProblem, ConnectTypeError

        builder = self._builder(OutputPortSpec(MatrixPayload, components=1), InputPortSpec(HsbkColorPayload))
        with pytest.raises(
            ConnectTypeError,
            match=r"a\.out emits 1 columns, but b\.in takes HsbkColorPayload \(4 components\)",
        ) as caught:
            builder.connect("a", "out", "b", "in")
        assert caught.value.problem is ConnectProblem.COMPONENTS
        assert (caught.value.supplied, caught.value.takes) == (1, 4)

    def test_another_color_type_still_needs_a_color_node(self) -> None:
        from rasl.color.payloads import HsbkColorPayload, RgbColorPayload
        from rasl.graph import ConnectProblem, ConnectTypeError

        builder = self._builder(OutputPortSpec(RgbColorPayload), InputPortSpec(HsbkColorPayload))
        with pytest.raises(ConnectTypeError) as caught:
            builder.connect("a", "out", "b", "in")
        assert caught.value.problem is ConnectProblem.TYPE

    def test_an_unknown_width_is_checked_on_the_first_frame(self) -> None:
        import numpy as np

        from rasl.color.payloads import HsbkColorPayload
        from rasl.graph import CoercionError
        from rasl.signal import Frame

        builder = self._builder(OutputPortSpec(MatrixPayload, count=2), InputPortSpec(HsbkColorPayload))
        builder.connect("a", "out", "b", "in")
        program = builder.build().input_programs[("b", "in")]

        def frames(columns: int):
            frame = Frame(
                topic="t", timestamp=0.0, payload=MatrixPayload(np.zeros((2, columns), dtype=np.float32))
            )
            return lambda *_: frame

        delivered = program.populate(0, frames(4))
        assert isinstance(delivered.payload, HsbkColorPayload)
        with pytest.raises(
            CoercionError,
            match=r"a\.out into b\.in: MatrixPayload of 1 columns cannot be made a HsbkColorPayload \(4 components\)",
        ) as caught:
            program.populate(0, frames(1))
        assert (caught.value.supplied, caught.value.takes) == (1, 4)

    def test_a_generic_color_of_another_model_fails_on_its_first_frame(self) -> None:
        import numpy as np

        from rasl.color import ColorPayload
        from rasl.color.payloads import RgbColorPayload
        from rasl.graph import CoercionError
        from rasl.signal import Frame

        builder = self._builder(OutputPortSpec(ColorPayload, count=2), InputPortSpec(RgbColorPayload))
        builder.connect("a", "out", "b", "in")
        program = builder.build().input_programs[("b", "in")]

        def frames(model: str):
            frame = Frame(
                topic="t", timestamp=0.0, payload=ColorPayload(np.zeros((2, 3), dtype=np.float32), model)
            )
            return lambda *_: frame

        assert isinstance(program.populate(0, frames("srgb")).payload, RgbColorPayload)
        with pytest.raises(CoercionError, match="model hsl cannot be made a RgbColorPayload"):
            program.populate(0, frames("hsl"))

    def test_a_matrix_feeds_a_bool_port_as_a_mask(self) -> None:
        import numpy as np

        from rasl.signal import BoolPayload, Frame

        builder = self._builder(OutputPortSpec(MatrixPayload, count=2), InputPortSpec(BoolPayload))
        builder.connect("a", "out", "b", "in")
        program = builder.build().input_programs[("b", "in")]
        frame = Frame(
            topic="t", timestamp=0.0, payload=MatrixPayload(np.array([[0.0], [0.4]], dtype=np.float32))
        )
        delivered = program.populate(0, lambda *_: frame)
        assert isinstance(delivered.payload, BoolPayload)
        assert delivered.payload.data.tolist() == [[0.0], [1.0]]


class TestPlanWiring:
    """ExecutionPlan.wiring: which of a node's ports have edges."""

    def test_wiring_lists_connected_inputs_and_outputs(self) -> None:
        from rasl.graph import GraphBuilder
        from rasl.graph.node import BaseNode, TickContext, Wiring
        from rasl.graph.ports import InputPortSpec, OutputPortSpec, PortGroup
        from rasl.signal import MatrixPayload

        class _Node(BaseNode):
            def __init__(self, node_id: str) -> None:
                self.id = node_id
                self.inputs = PortGroup.inputs(a=InputPortSpec(MatrixPayload), b=InputPortSpec(MatrixPayload))
                self.outputs = PortGroup.outputs(
                    x=OutputPortSpec(MatrixPayload, count=1), y=OutputPortSpec(MatrixPayload, count=1)
                )

            async def pull(self, tick: TickContext) -> None:
                """Do nothing."""

        builder = GraphBuilder()
        for node_id in ("one", "two"):
            builder.add_node(_Node(node_id))
        builder.connect("one", "x", "two", "a")
        plan = builder.build()
        assert plan.wiring("one") == Wiring(outputs=frozenset({"x"}))
        assert plan.wiring("two") == Wiring(inputs=frozenset({"a"}))


class MockRateNode(MockTransformNode):
    """A transform whose ``rate`` input is a feedback port."""

    inputs = PortGroup.inputs(
        input=InputPortSpec(MatrixPayload),
        rate=InputPortSpec(MatrixPayload, feedback=True),
    )


def _loop_through_rate(builder: GraphBuilder, order: tuple[str, ...] = ("c", "b", "a")) -> None:
    """a -> b -> c -> a.rate, nodes added in ``order``, then a source feeding a."""
    nodes = {"a": MockRateNode("a"), "b": MockTransformNode("b"), "c": MockTransformNode("c")}
    for node_id in order:
        builder.add_node(nodes[node_id])
    builder.add_node(MockSourceNode("src"))
    builder.connect("src", "output", "a", "input")
    builder.connect("a", "output", "b", "input")
    builder.connect("b", "output", "c", "input")
    builder.connect("c", "output", "a", "rate")


class TestFeedbackPorts:
    """An edge into a feedback port is always a back edge: never a cycle to warn about."""

    @pytest.mark.parametrize("order", [("a", "b", "c"), ("c", "b", "a"), ("b", "c", "a")])
    def test_a_loop_closed_through_a_feedback_port_builds_without_a_cycle_warning(self, order) -> None:
        builder = GraphBuilder()
        _loop_through_rate(builder, order)
        with warnings.catch_warnings():
            warnings.simplefilter("error", CycleWarning)
            plan = builder.build(allow_cycles=False)
        topo = plan.topological_order
        assert topo.index("a") < topo.index("b") < topo.index("c")
        assert plan.back_edges == frozenset({("c", "output", "a", "rate")})

    def test_the_input_program_reads_the_feedback_edge_as_a_back_edge(self) -> None:
        builder = GraphBuilder()
        _loop_through_rate(builder)
        plan = builder.build()
        assert plan.input_programs[("a", "rate")].passthrough_is_back_edge
        assert not plan.input_programs[("a", "input")].passthrough_is_back_edge

    def test_a_separate_cycle_in_the_same_graph_still_warns(self) -> None:
        builder = GraphBuilder()
        _loop_through_rate(builder)
        builder.add_node(MockTransformNode("x"))
        builder.add_node(MockTransformNode("y"))
        builder.connect("x", "output", "y", "input")
        builder.connect("y", "output", "x", "input")
        with pytest.warns(CycleWarning) as caught:
            builder.build()
        message = str(caught[0].message)
        assert "x" in message and "a →" not in message


@register_node("TestBuilderRgbOnly")
class _RgbOnly(BaseNode):
    """A node whose one input takes sRGB colours only."""

    class Config(TransformNodeConfig):
        """No settings."""

    inputs = PortGroup.inputs(input=InputPortSpec(RgbColorPayload))

    async def pull(self, tick) -> None:
        """Read nothing."""


class TestOutputTypes:
    """The plan fixes each output's type once (``ExecutionPlan.output_types``)."""

    LAB = "node literal lab color:oklab [[0.5, 0.1, 0.0], [0.7, 0.0, 0.2]];"

    @staticmethod
    def _plan(*lines: str) -> ExecutionPlan:
        from rasl.config.build import parse_config

        return parse_config("graph {\n" + "\n".join(lines) + "\n}\n")

    def test_every_output_whose_type_resolves_has_one_and_a_pass_through_has_what_feeds_it(self) -> None:
        from rasl.color import OklabColorPayload

        plan = self._plan(
            self.LAB,
            "node Smooth s { connect lab input; }",
            "node Math m { operation multiply; constant_b 0.5; connect s a; }",
            "node ConsoleSink out { fps 10; connect m; }",
        )
        assert plan.output_types[("lab", "out")] is OklabColorPayload
        assert plan.output_types[("s", "output")] is OklabColorPayload
        assert plan.output_types[("m", "out")] is OklabColorPayload

    def test_sources_of_different_types_into_one_input_leave_the_declared_type(self) -> None:
        plan = self._plan(
            "node literal x matrix [[0.1, 0.2]];",
            "node literal y matrix [[0.3, 0.4]];",
            "node Math m { operation add; connect x a; connect y b; }",
            "node ConsoleSink out { fps 10; connect m; }",
        )
        assert plan.output_types[("m", "out")] is MatrixPayload

    @pytest.mark.parametrize("port", ["a", "b"])
    def test_colours_of_two_models_into_one_math_input_are_refused_naming_the_node(self, port: str) -> None:
        from rasl.config.document import ConfigError

        with pytest.raises(
            ConfigError, match="one port whose type m passes on takes colours of one model only"
        ):
            self._plan(
                self.LAB,
                "node literal hsl color:hsl [[0.1, 0.2, 0.3]];",
                f"node Math m {{ operation add; connect lab {port}[0~2]; connect hsl {port}[2~3]; }}",
            )

    def test_a_refusal_names_every_input_the_type_comes_from(self) -> None:
        from rasl.config.document import ConfigError

        with pytest.raises(ConfigError, match="passes on OklabColorPayload from its 'a/b' input"):
            self._plan(
                self.LAB,
                "node literal one matrix [[1]];",
                "node Math m { operation multiply; connect lab a; connect one b; }",
                "node TestBuilderRgbOnly t { connect m; }",
            )

    def test_a_pass_through_wider_than_the_type_it_carries_is_refused_naming_both_widths(self) -> None:
        from rasl.config.document import ConfigError

        with pytest.raises(
            ConfigError, match=r"m\.out carries OklabColorPayload \(3 wide\) from its 'a' input.*4 wide"
        ):
            self._plan(
                self.LAB,
                "node literal four matrix [[1, 2, 3, 4], [1, 2, 3, 4]];",
                "node Math m { operation add; connect lab a; connect four b; }",
            )

    def test_a_pass_through_as_wide_as_the_type_it_carries_loads(self) -> None:
        plan = self._plan(self.LAB, "node Math m { operation add; constant_b 0.1; connect lab a; }")
        assert plan.output_counts[("m", "out")] == 2
