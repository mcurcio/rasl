"""Color payloads: the generic class and each model's own class."""

from __future__ import annotations

import warnings

import numpy as np
import pytest

from rasl.color import (
    ColorPayload,
    HsbkColorPayload,
    HslColorPayload,
    LinearRgbColorPayload,
    OkhslColorPayload,
    OkhsvColorPayload,
    OklabColorPayload,
    OklchColorPayload,
    Rec709RgbPrimeColorPayload,
    RgbColorPayload,
    RgbwColorPayload,
    as_model,
    convert,
    picture_cells,
)
from rasl.signal import MatrixPayload, PayloadCoercionError

MODEL_CLASSES = [
    RgbColorPayload,
    LinearRgbColorPayload,
    Rec709RgbPrimeColorPayload,
    HslColorPayload,
    OklabColorPayload,
    OklchColorPayload,
    OkhslColorPayload,
    OkhsvColorPayload,
    RgbwColorPayload,
    HsbkColorPayload,
]


@pytest.mark.parametrize("cls", MODEL_CLASSES)
def test_repeat_keeps_the_class_and_the_component_count(cls) -> None:
    payload = cls(np.full((2, cls.components), 0.25, dtype=np.float32))
    repeated = payload.repeat(3)
    assert type(repeated) is cls
    assert repeated.data.shape == (6, cls.components)
    assert repeated.model == payload.model


def test_repeat_once_is_the_same_payload() -> None:
    payload = RgbColorPayload(np.zeros((2, 3), dtype=np.float32))
    assert payload.repeat(1) is payload


@pytest.mark.parametrize(("model", "components"), [("srgb", 3), ("oklch", 3), ("rgbw", 4), ("hsbk", 4)])
def test_the_generic_class_takes_its_component_count_from_the_model(model: str, components: int) -> None:
    payload = ColorPayload(np.zeros((2, components), dtype=np.float32), model=model)
    assert payload.data.shape == (2, components)
    assert payload.repeat(2).data.shape == (4, components)
    with pytest.raises(ValueError, match=f"expects data with {components} components"):
        ColorPayload(np.zeros((2, components + 1), dtype=np.float32), model=model)


@pytest.mark.parametrize("cls", MODEL_CLASSES)
def test_every_color_class_has_the_color_repr(cls) -> None:
    payload = cls(np.zeros((1, cls.components), dtype=np.float32))
    assert payload.model in repr(payload) or type(payload).__name__ in repr(payload)
    assert repr(payload) != object.__repr__(payload)


def test_channel_properties_read_and_write_a_component() -> None:
    payload = HslColorPayload(np.array([[0.1, 0.2, 0.3], [0.4, 0.5, 0.6]], dtype=np.float32))
    np.testing.assert_allclose(payload.hue, [0.1, 0.4])
    np.testing.assert_allclose(payload.saturation, [0.2, 0.5])
    payload.hue = 0.9
    np.testing.assert_allclose(payload.data[:, 0], [0.9, 0.9])
    hsbk = HsbkColorPayload(np.zeros((2, 4), dtype=np.float32))
    hsbk.kelvin = [0.25, 0.75]
    np.testing.assert_allclose(hsbk.data[:, 3], [0.25, 0.75])


def test_rgb_is_a_name_for_the_srgb_payload() -> None:
    from rasl.signal import get_payload_type

    assert get_payload_type("color:rgb") is RgbColorPayload
    assert get_payload_type("color:srgb") is RgbColorPayload


@pytest.mark.parametrize("cls", MODEL_CLASSES)
def test_repr_names_the_class(cls) -> None:
    assert repr(cls(np.zeros((1, cls.components), dtype=np.float32))).startswith(cls.__name__ + "<")


def test_picture_cells_reads_a_plain_k_x_3_matrix_as_srgb_clipped_with_nan_as_0() -> None:
    data = np.array([[0.2, np.nan, 1.5], [-0.1, 0.5, 0.25]], dtype=np.float32)
    want = np.clip(np.nan_to_num(data, nan=0.0), 0.0, 1.0)  # the old reading of a plain matrix
    np.testing.assert_array_equal(picture_cells(MatrixPayload(data)), want)
    np.testing.assert_array_equal(picture_cells(RgbColorPayload(data)), want)


def test_picture_cells_converts_any_model_and_reads_a_nan_row_as_0_without_a_warning() -> None:


    srgb = np.array([[1.0, 0.0, 0.0], [0.0, 0.5, 1.0]], dtype=np.float32)
    oklab = OklabColorPayload(RgbColorPayload(srgb).to_model(OklabColorPayload).data)
    np.testing.assert_allclose(picture_cells(oklab), srgb, atol=1e-4)
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        cells = picture_cells(OklabColorPayload(np.array([[np.nan, 0.1, 0.1], [0.5, 0.0, 0.0]], np.float32)))
    assert cells[0].tolist() == [0.0, 0.0, 0.0] and np.isfinite(cells).all()


def test_picture_cells_refuses_a_plain_matrix_that_is_not_3_wide() -> None:
    with pytest.raises(PayloadCoercionError, match="4 columns"):
        picture_cells(MatrixPayload(np.zeros((2, 4), np.float32)))


def test_as_model_hands_back_a_payload_already_of_the_model_itself() -> None:
    lab = OklabColorPayload(np.array([[0.5, 0.1, -0.1], [np.nan, 0, 0]], np.float32))
    assert as_model(lab, OklabColorPayload) is lab


def test_as_model_retypes_a_generic_color_of_the_model_without_converting() -> None:
    generic = ColorPayload(np.array([[0.5, 0.1, -0.1]], np.float32), model="oklab")
    out = as_model(generic, OklabColorPayload)
    assert type(out) is OklabColorPayload
    assert np.shares_memory(out.data, generic.data)


def test_as_model_converts_any_other_model_and_keeps_a_nan_row_nan_without_a_warning() -> None:
    srgb = np.array([[1.0, 0.0, 0.0], [np.nan, 0.5, 0.5], [0.2, 0.4, 0.6]], np.float32)
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        out = as_model(RgbColorPayload(srgb), OklchColorPayload)
    assert type(out) is OklchColorPayload
    assert np.isnan(out.data[1]).all()
    want = convert(srgb[[0, 2]], "srgb", "oklch")
    np.testing.assert_allclose(out.data[[0, 2]], want, atol=1e-6)


def test_as_model_reads_a_plain_k_x_3_matrix_as_srgb() -> None:
    out = as_model(MatrixPayload(np.array([[0.0, 0.0, 1.0]], np.float32)), OklabColorPayload)
    np.testing.assert_allclose(out.data, convert(np.array([[0, 0, 1]], np.float32), "srgb", "oklab"), atol=1e-6)


def test_as_model_refuses_the_generic_type_and_a_plain_matrix_not_3_wide() -> None:
    with pytest.raises(TypeError, match="concrete"):
        as_model(RgbColorPayload(np.zeros((1, 3), np.float32)), ColorPayload)
    with pytest.raises(PayloadCoercionError):
        as_model(MatrixPayload(np.zeros((2, 1), np.float32)), OklabColorPayload)

