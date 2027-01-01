//! The message each recorded frame is saved as, in Protocol Buffers, and its description.
//!
//! A recording carries the description ([`descriptor_set`]), so any MCAP reader with protobuf
//! support reads it without knowing rasl. In `.proto` form:
//!
//! ```text
//! message Frame {
//!   double tick_time = 1;       // when the tick ran, seconds on rasl's clock
//!   double timestamp = 2;       // the frame's own time, on the same clock
//!   bool carried_over = 3;      // an earlier frame, repeated to open the file
//!   string topic = 4;
//!   string payload_type = 5;    // MatrixPayload, RgbColorPayload, CounterPayload, ...
//!   string color_model = 6;     // srgb, oklab, ...; empty when it is no color
//!   string color_encoding = 7;
//!   uint32 rows = 8;            // a matrix: rows x columns values, row by row
//!   uint32 columns = 9;
//!   repeated float values = 10;
//!   Count count = 11;           // a counter, which has no values
//!   repeated Detail metadata = 12;
//! }
//! message Count { uint64 value = 1; uint64 modulus = 2; }
//! message Detail {
//!   string key = 1;
//!   oneof value { bool flag = 2; int64 integer = 3; double number = 4; string text = 5; }
//! }
//! ```

use prost::Message;
use prost_types::field_descriptor_proto::{Label, Type};
use prost_types::{
    DescriptorProto, FieldDescriptorProto, FileDescriptorProto, FileDescriptorSet,
    OneofDescriptorProto,
};
use rasl_signal::{MetaValue, Metadata};

/// The message type's full name, which an MCAP schema is named by.
pub const SCHEMA_NAME: &str = "rasl.recording.Frame";

/// One recorded frame.
#[derive(Clone, PartialEq, Message)]
pub struct Recorded {
    /// When the tick ran, seconds on rasl's clock.
    #[prost(double, tag = "1")]
    pub tick_time: f64,
    /// The frame's own timestamp, on the same clock.
    #[prost(double, tag = "2")]
    pub timestamp: f64,
    /// Whether this is an earlier frame, repeated so that the file opens with the input's value.
    #[prost(bool, tag = "3")]
    pub carried_over: bool,
    /// The frame's topic.
    #[prost(string, tag = "4")]
    pub topic: String,
    /// The payload type's name.
    #[prost(string, tag = "5")]
    pub payload_type: String,
    /// The color model, for a color.
    #[prost(string, tag = "6")]
    pub color_model: String,
    /// The color encoding, for a color.
    #[prost(string, tag = "7")]
    pub color_encoding: String,
    /// A matrix's rows.
    #[prost(uint32, tag = "8")]
    pub rows: u32,
    /// A matrix's columns.
    #[prost(uint32, tag = "9")]
    pub columns: u32,
    /// A matrix's values, row by row.
    #[prost(float, repeated, tag = "10")]
    pub values: Vec<f32>,
    /// A counter's reading.
    #[prost(message, optional, tag = "11")]
    pub count: Option<Count>,
    /// The frame's metadata, by key.
    #[prost(message, repeated, tag = "12")]
    pub metadata: Vec<Detail>,
}

/// A counter's reading.
#[derive(Clone, Copy, PartialEq, Eq, Message)]
pub struct Count {
    /// The count.
    #[prost(uint64, tag = "1")]
    pub value: u64,
    /// What it wraps at.
    #[prost(uint64, tag = "2")]
    pub modulus: u64,
}

/// One metadata entry.
#[derive(Clone, PartialEq, Message)]
pub struct Detail {
    /// Its key.
    #[prost(string, tag = "1")]
    pub key: String,
    /// Its value.
    #[prost(oneof = "DetailValue", tags = "2, 3, 4, 5")]
    pub value: Option<DetailValue>,
}

/// A metadata entry's value.
#[derive(Clone, PartialEq, prost::Oneof)]
pub enum DetailValue {
    /// A boolean.
    #[prost(bool, tag = "2")]
    Flag(bool),
    /// An integer.
    #[prost(int64, tag = "3")]
    Integer(i64),
    /// A float.
    #[prost(double, tag = "4")]
    Number(f64),
    /// Text.
    #[prost(string, tag = "5")]
    Text(String),
}

/// A frame's metadata as it is saved.
pub fn details(metadata: &Metadata) -> Vec<Detail> {
    metadata
        .iter()
        .map(|(key, value)| Detail {
            key: key.to_string(),
            value: Some(match value {
                MetaValue::Bool(v) => DetailValue::Flag(*v),
                MetaValue::Int(v) => DetailValue::Integer(*v),
                MetaValue::Float(v) => DetailValue::Number(*v),
                MetaValue::Str(v) => DetailValue::Text(v.to_string()),
            }),
        })
        .collect()
}

/// A field of a message: its number, name and type, and whether it repeats.
fn field(number: i32, name: &str, ty: Type, repeated: bool) -> FieldDescriptorProto {
    FieldDescriptorProto {
        name: Some(name.into()),
        number: Some(number),
        label: Some(if repeated {
            Label::Repeated
        } else {
            Label::Optional
        } as i32),
        r#type: Some(ty as i32),
        ..Default::default()
    }
}

/// A field holding another message of this file.
fn nested(number: i32, name: &str, message: &str, repeated: bool) -> FieldDescriptorProto {
    FieldDescriptorProto {
        type_name: Some(format!(".rasl.recording.{message}")),
        ..field(number, name, Type::Message, repeated)
    }
}

/// The description of [`Recorded`], encoded: the data of an MCAP schema with the encoding
/// `protobuf`.
pub fn descriptor_set() -> Vec<u8> {
    let message = |name: &str, field: Vec<FieldDescriptorProto>| DescriptorProto {
        name: Some(name.into()),
        field,
        ..Default::default()
    };
    let choice = |number, name, ty| FieldDescriptorProto {
        oneof_index: Some(0),
        ..field(number, name, ty, false)
    };
    let detail = DescriptorProto {
        oneof_decl: vec![OneofDescriptorProto {
            name: Some("value".into()),
            ..Default::default()
        }],
        ..message(
            "Detail",
            vec![
                field(1, "key", Type::String, false),
                choice(2, "flag", Type::Bool),
                choice(3, "integer", Type::Int64),
                choice(4, "number", Type::Double),
                choice(5, "text", Type::String),
            ],
        )
    };
    let frame = message(
        "Frame",
        vec![
            field(1, "tick_time", Type::Double, false),
            field(2, "timestamp", Type::Double, false),
            field(3, "carried_over", Type::Bool, false),
            field(4, "topic", Type::String, false),
            field(5, "payload_type", Type::String, false),
            field(6, "color_model", Type::String, false),
            field(7, "color_encoding", Type::String, false),
            field(8, "rows", Type::Uint32, false),
            field(9, "columns", Type::Uint32, false),
            field(10, "values", Type::Float, true),
            nested(11, "count", "Count", false),
            nested(12, "metadata", "Detail", true),
        ],
    );
    let count = message(
        "Count",
        vec![
            field(1, "value", Type::Uint64, false),
            field(2, "modulus", Type::Uint64, false),
        ],
    );
    FileDescriptorSet {
        file: vec![FileDescriptorProto {
            name: Some("rasl/recording.proto".into()),
            package: Some("rasl.recording".into()),
            message_type: vec![frame, count, detail],
            syntax: Some("proto3".into()),
            ..Default::default()
        }],
    }
    .encode_to_vec()
}
