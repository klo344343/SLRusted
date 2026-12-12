//! DisplayKit (15.0): the server-driven HUD canvas overlay system
//! (`DisplayKitManager`/`DisplayCanvas` in `Northwood.SCPSL`), rendered
//! client-side by `DisplayKitInstance`.
//!
//! The vanilla 15.0 server assembly contains no canvas consumers: canvases are
//! created only through the plugin-facing API (LabApi `DisplayKit` extensions).
//! This module implements the proven server slice of that contract, transcribed
//! from the 15.0 sources (`DisplayKit.Elements.Element<T>`, `DisplayCanvas`,
//! `DisplayKit.Data.*`, `DisplayKit.WritersReaders.*`, `DisplayKit.Messages.*`):
//!
//! - all seven `DisplayKit.Messages` payloads (construct/update/add/remove are
//!   the element-tree forms; constructed/destroy/visibility are plain structs);
//! - the element tree (`DisplayCanvas` type 0, `DisplayElement` type 1,
//!   `DisplayText` type 2 — `DisplayKitManager.DefinedConstructors` order) with
//!   per-group dirty/not-nullable bit tracking exactly as the native setters do;
//! - a [`CanvasRegistry`] mirroring `DisplayCanvas` server lifecycle: recyclable
//!   ids (`RecyclableIdGenerator`), spawn to observers as `Constructing`, the
//!   constructed ack transitioning only the sender's own already-issued canvas
//!   (`InternalPlayerCanvasConstructed` gate), visibility/destroy fan-out and the
//!   `CheckChanges` update flush.
//!
//! Client rendering of any of this is not verified without the original 15.0
//! client (`CLIENT_QA_REQUIRED`); nothing here spawns a canvas on its own.

use std::collections::{HashMap, VecDeque};

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use sl_net::ConnectionId;

/// `DisplayKit.Messages.ConstructCanvasMessage` (server -> client).
pub const CONSTRUCT_CANVAS_MESSAGE: &str = "DisplayKit.Messages.ConstructCanvasMessage";
/// `DisplayKit.Messages.UpdateCanvasMessage` (server -> client, id-only struct).
pub const UPDATE_CANVAS_MESSAGE: &str = "DisplayKit.Messages.UpdateCanvasMessage";
/// `DisplayKit.Messages.AddElementMessage` (server -> client, id-only struct).
pub const ADD_ELEMENT_MESSAGE: &str = "DisplayKit.Messages.AddElementMessage";
/// `DisplayKit.Messages.RemoveElementMessage` (server -> client, id-only struct).
pub const REMOVE_ELEMENT_MESSAGE: &str = "DisplayKit.Messages.RemoveElementMessage";
/// `DisplayKit.Messages.CanvasConstructedMessage` (client -> server ack).
pub const CANVAS_CONSTRUCTED_MESSAGE: &str = "DisplayKit.Messages.CanvasConstructedMessage";
/// `DisplayKit.Messages.DestroyCanvasMessage` (server -> client).
pub const DESTROY_CANVAS_MESSAGE: &str = "DisplayKit.Messages.DestroyCanvasMessage";
/// `DisplayKit.Messages.CanvasVisibilityMessage` (server -> client).
pub const CANVAS_VISIBILITY_MESSAGE: &str = "DisplayKit.Messages.CanvasVisibilityMessage";

/// Reads a `CanvasConstructedMessage`/`DestroyCanvasMessage` payload: one `int` id.
pub fn read_canvas_id(payload: &[u8]) -> Result<i32, ReadError> {
    if payload.len() != 4 {
        return Err(ReadError::EndOfStream {
            needed: 4,
            remaining: payload.len(),
        });
    }
    NetworkReader::new(payload).read_i32()
}

/// Writes a canvas id payload (constructed ack / destroy notification).
pub fn write_canvas_id(id: i32) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_i32(id);
    w.into_bytes()
}

/// Reads a `CanvasVisibilityMessage` payload: `int` id + `bool` visible.
pub fn read_canvas_visibility(payload: &[u8]) -> Result<(i32, bool), ReadError> {
    if payload.len() != 5 {
        return Err(ReadError::EndOfStream {
            needed: 5,
            remaining: payload.len(),
        });
    }
    let mut r = NetworkReader::new(payload);
    Ok((r.read_i32()?, r.read_bool()?))
}

/// Writes a `CanvasVisibilityMessage` payload.
pub fn write_canvas_visibility(id: i32, visible: bool) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_i32(id).write_bool(visible);
    w.into_bytes()
}

/// Writes a `RemoveElementMessage` payload: root canvas `int` + element `int`
/// (`Element.RemoveElementForObservers`).
pub fn remove_element_payload(root_id: i32, element_id: i32) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_i32(root_id).write_i32(element_id);
    w.into_bytes()
}

// ---------------------------------------------------------------------------
// Wire constants (DisplayKitDirtyBits; element type ids by constructor order).
// ---------------------------------------------------------------------------

/// `DisplayKitDirtyBits.Id` / element-level id bit.
pub const BIT_ID: u64 = 1;
/// `DisplayKitDirtyBits.Border`.
pub const BIT_BORDER: u64 = 2;
/// `DisplayKitDirtyBits.Background`.
pub const BIT_BACKGROUND: u64 = 4;
/// `DisplayKitDirtyBits.Display`.
pub const BIT_DISPLAY: u64 = 8;
/// `DisplayKitDirtyBits.Flex`.
pub const BIT_FLEX: u64 = 16;
/// `DisplayKitDirtyBits.Position`.
pub const BIT_POSITION: u64 = 32;
/// `DisplayKitDirtyBits.Size`.
pub const BIT_SIZE: u64 = 64;
/// `DisplayKitDirtyBits.Spacing`.
pub const BIT_SPACING: u64 = 128;
/// `DisplayKitDirtyBits.Transform`.
pub const BIT_TRANSFORM: u64 = 256;
/// `DisplayKitDirtyBits.Text`.
pub const BIT_TEXT: u64 = 512;
/// `DisplayKitDirtyBits.SortOrder` (canvas) / `ContentValue` (text), same bit.
pub const BIT_SORT_ORDER_OR_CONTENT: u64 = 1024;
/// `DisplayKitDirtyBits.Align`.
pub const BIT_ALIGN: u64 = 4096;

/// Element type id 0: `DisplayCanvas` (first `DefinedConstructors` entry).
pub const TYPE_CANVAS: u8 = 0;
/// Element type id 1: `DisplayElement`.
pub const TYPE_ELEMENT: u8 = 1;
/// Element type id 2: `DisplayText`.
pub const TYPE_TEXT: u8 = 2;

/// `StyleKeyword.Undefined`: the only keyword that carries a payload on the wire
/// (`DisplayKit.WritersReaders` writers).
pub const KW_UNDEFINED: u8 = 0;
/// `StyleKeyword.Null`: the default "unset" keyword of every style field.
pub const KW_NULL: u8 = 1;
/// `StyleKeyword.Auto`.
pub const KW_AUTO: u8 = 2;

/// `DisplayKit.Enums.CanvasVisibility.Hidden` (schema enum value 0).
pub const VIS_HIDDEN: u8 = 0;
/// `DisplayKit.Enums.CanvasVisibility.Visible` (schema enum value 1, the default).
pub const VIS_VISIBLE: u8 = 1;

// ---------------------------------------------------------------------------
// Style values (`UnityEngine.UIElements` structs + `DisplayKit.WritersReaders`).
// ---------------------------------------------------------------------------

/// `UnityEngine.UIElements.Length`: float + unit byte (unit values are Unity's
/// `LengthUnit`; stored raw, the server never interprets them).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Length {
    pub value: f32,
    pub unit: u8,
}

/// `StyleFloat`: keyword byte, then the float iff keyword is `Undefined`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StyleFloat {
    pub keyword: u8,
    pub value: f32,
}

impl Default for StyleFloat {
    fn default() -> Self {
        Self::null()
    }
}

impl StyleFloat {
    pub const fn null() -> Self {
        Self {
            keyword: KW_NULL,
            value: 0.0,
        }
    }
    pub const fn value(value: f32) -> Self {
        Self {
            keyword: KW_UNDEFINED,
            value,
        }
    }
    pub const fn keyword(keyword: u8) -> Self {
        Self {
            keyword,
            value: 0.0,
        }
    }
}

/// `StyleLength`: keyword byte, then a `Length` iff keyword is `Undefined`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StyleLength {
    pub keyword: u8,
    pub value: Length,
}

impl Default for StyleLength {
    fn default() -> Self {
        Self::null()
    }
}

impl StyleLength {
    pub const fn null() -> Self {
        Self {
            keyword: KW_NULL,
            value: Length {
                value: 0.0,
                unit: 0,
            },
        }
    }
    pub const fn value(value: Length) -> Self {
        Self {
            keyword: KW_UNDEFINED,
            value,
        }
    }
    pub const fn keyword(keyword: u8) -> Self {
        Self {
            keyword,
            value: Length {
                value: 0.0,
                unit: 0,
            },
        }
    }
}

/// `StyleColor`: keyword byte, then a Unity `Color` (4 floats, Mirror
/// `WriteBlittable`) iff keyword is `Undefined`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StyleColor {
    pub keyword: u8,
    pub value: [f32; 4],
}

impl Default for StyleColor {
    fn default() -> Self {
        Self::null()
    }
}

impl StyleColor {
    pub const fn null() -> Self {
        Self {
            keyword: KW_NULL,
            value: [0.0; 4],
        }
    }
    pub const fn value(value: [f32; 4]) -> Self {
        Self {
            keyword: KW_UNDEFINED,
            value,
        }
    }
    pub const fn keyword(keyword: u8) -> Self {
        Self {
            keyword,
            value: [0.0; 4],
        }
    }
}

/// `StyleEnum<T>`: keyword byte, then the enum as `int` iff keyword is
/// `Undefined` (`StyleEnumWriterReader` uses `Convert.ToInt32`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StyleEnum {
    pub keyword: u8,
    pub value: i32,
}

impl Default for StyleEnum {
    fn default() -> Self {
        Self::null()
    }
}

impl StyleEnum {
    pub const fn null() -> Self {
        Self {
            keyword: KW_NULL,
            value: 0,
        }
    }
    pub const fn value(value: i32) -> Self {
        Self {
            keyword: KW_UNDEFINED,
            value,
        }
    }
    pub const fn keyword(keyword: u8) -> Self {
        Self { keyword, value: 0 }
    }
}

/// `StyleTextShadow`: keyword, then color + blur + offset iff `Undefined`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StyleTextShadow {
    pub keyword: u8,
    pub color: [f32; 4],
    pub blur_radius: f32,
    pub offset: [f32; 2],
}

impl Default for StyleTextShadow {
    fn default() -> Self {
        Self::null()
    }
}

impl StyleTextShadow {
    pub const fn null() -> Self {
        Self {
            keyword: KW_NULL,
            color: [0.0; 4],
            blur_radius: 0.0,
            offset: [0.0; 2],
        }
    }
    pub const fn value(color: [f32; 4], blur_radius: f32, offset: [f32; 2]) -> Self {
        Self {
            keyword: KW_UNDEFINED,
            color,
            blur_radius,
            offset,
        }
    }
}

/// `StyleTranslate` and `StyleTransformOrigin` share one wire shape:
/// keyword, then x length + y length + z float iff `Undefined`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StyleTranslate {
    pub keyword: u8,
    pub x: Length,
    pub y: Length,
    pub z: f32,
}

impl Default for StyleTranslate {
    fn default() -> Self {
        Self::null()
    }
}

impl StyleTranslate {
    pub const fn null() -> Self {
        Self {
            keyword: KW_NULL,
            x: Length {
                value: 0.0,
                unit: 0,
            },
            y: Length {
                value: 0.0,
                unit: 0,
            },
            z: 0.0,
        }
    }
    pub const fn value(x: Length, y: Length, z: f32) -> Self {
        Self {
            keyword: KW_UNDEFINED,
            x,
            y,
            z,
        }
    }
}

/// `StyleScale`: keyword, then a `Vector2` iff `Undefined`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StyleScale {
    pub keyword: u8,
    pub value: [f32; 2],
}

impl Default for StyleScale {
    fn default() -> Self {
        Self::null()
    }
}

impl StyleScale {
    pub const fn null() -> Self {
        Self {
            keyword: KW_NULL,
            value: [0.0; 2],
        }
    }
    pub const fn value(value: [f32; 2]) -> Self {
        Self {
            keyword: KW_UNDEFINED,
            value,
        }
    }
}

/// `StyleRotate`: keyword, then angle float + unit byte iff `Undefined`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StyleRotate {
    pub keyword: u8,
    pub angle: f32,
    pub unit: u8,
}

impl Default for StyleRotate {
    fn default() -> Self {
        Self::null()
    }
}

impl StyleRotate {
    pub const fn null() -> Self {
        Self {
            keyword: KW_NULL,
            angle: 0.0,
            unit: 0,
        }
    }
    pub const fn value(angle: f32, unit: u8) -> Self {
        Self {
            keyword: KW_UNDEFINED,
            angle,
            unit,
        }
    }
}

fn write_length(w: &mut NetworkWriter, v: Length) {
    w.write_f32(v.value).write_u8(v.unit);
}

fn write_style_float(w: &mut NetworkWriter, v: StyleFloat) {
    w.write_u8(v.keyword);
    if v.keyword == KW_UNDEFINED {
        w.write_f32(v.value);
    }
}

fn write_style_length(w: &mut NetworkWriter, v: StyleLength) {
    w.write_u8(v.keyword);
    if v.keyword == KW_UNDEFINED {
        write_length(w, v.value);
    }
}

fn write_style_color(w: &mut NetworkWriter, v: StyleColor) {
    w.write_u8(v.keyword);
    if v.keyword == KW_UNDEFINED {
        for c in v.value {
            w.write_f32(c);
        }
    }
}

fn write_style_enum(w: &mut NetworkWriter, v: StyleEnum) {
    w.write_u8(v.keyword);
    if v.keyword == KW_UNDEFINED {
        w.write_i32(v.value);
    }
}

fn write_style_text_shadow(w: &mut NetworkWriter, v: StyleTextShadow) {
    w.write_u8(v.keyword);
    if v.keyword == KW_UNDEFINED {
        for c in v.color {
            w.write_f32(c);
        }
        w.write_f32(v.blur_radius).write_vector2(v.offset);
    }
}

fn write_style_translate(w: &mut NetworkWriter, v: StyleTranslate) {
    w.write_u8(v.keyword);
    if v.keyword == KW_UNDEFINED {
        write_length(w, v.x);
        write_length(w, v.y);
        w.write_f32(v.z);
    }
}

fn write_style_scale(w: &mut NetworkWriter, v: StyleScale) {
    w.write_u8(v.keyword);
    if v.keyword == KW_UNDEFINED {
        w.write_vector2(v.value);
    }
}

fn write_style_rotate(w: &mut NetworkWriter, v: StyleRotate) {
    w.write_u8(v.keyword);
    if v.keyword == KW_UNDEFINED {
        w.write_f32(v.angle).write_u8(v.unit);
    }
}

fn style_float_is_null(v: StyleFloat) -> bool {
    v.keyword == KW_NULL
}

fn style_length_is_null(v: StyleLength) -> bool {
    v.keyword == KW_NULL
}

fn style_color_is_null(v: StyleColor) -> bool {
    v.keyword == KW_NULL
}

fn style_enum_is_null(v: StyleEnum) -> bool {
    v.keyword == KW_NULL
}

/// `DirtyDataBase.SerializeGroup`: writes the distinct non-null values of the
/// included fields (all fields on `initial`, dirty ones otherwise), each once,
/// followed by a mask byte of the field indexes sharing that value. Included
/// null fields instead set their bit in the shared `nullable` accumulator.
fn write_value_group<T: Copy + PartialEq>(
    w: &mut NetworkWriter,
    initial: bool,
    dirty: u64,
    nullable: &mut u64,
    fields: &[(u64, T)],
    write: fn(&mut NetworkWriter, T),
    is_null: fn(T) -> bool,
) {
    let mut dict: Vec<(T, u8)> = Vec::new();
    for (index, (bit, value)) in fields.iter().enumerate() {
        if initial || dirty & bit != 0 {
            if is_null(*value) {
                *nullable |= bit;
            } else if let Some(entry) = dict.iter_mut().find(|entry| entry.0 == *value) {
                entry.1 |= 1 << index;
            } else {
                dict.push((*value, 1 << index));
            }
        }
    }
    w.write_u8(dict.len() as u8);
    for (value, mask) in dict {
        write(w, value);
        w.write_u8(mask);
    }
}

/// Whether a direct field is written: on `initial`, or when its dirty bit is set.
fn direct_included(initial: bool, dirty: u64, bit: u64) -> bool {
    initial || dirty & bit != 0
}

/// `DirtyDataBase.SetDirty` group-side half (the parent propagation happens in
/// `Element::mark_parent`).
fn group_touch(dirty: &mut u64, notnull: &mut u64, bit: u64, is_not_nullable: bool) {
    *dirty |= bit;
    if is_not_nullable {
        *notnull |= bit;
    } else {
        *notnull &= !bit;
    }
}

// ---------------------------------------------------------------------------
// Data groups (`DisplayKit.Data.*`). Field order and bits follow the native
// `FieldDefinition` tables; each group serializes as
// `u64 dirtyBits + body + u64 nullableBits` (`DirtyDataBase.InternalSerialize`).
// ---------------------------------------------------------------------------

/// `BorderData` (parent bit 2): colors 1/2/4/8, widths 16/32/64/128, radii
/// 256/512/1024/2048 — three deduplicated groups, in this order.
#[derive(Clone, Debug, Default)]
pub struct BorderData {
    pub dirty: u64,
    pub notnull: u64,
    pub top_color: StyleColor,
    pub bottom_color: StyleColor,
    pub left_color: StyleColor,
    pub right_color: StyleColor,
    pub top_width: StyleFloat,
    pub bottom_width: StyleFloat,
    pub left_width: StyleFloat,
    pub right_width: StyleFloat,
    pub top_left_radius: StyleLength,
    pub top_right_radius: StyleLength,
    pub bottom_left_radius: StyleLength,
    pub bottom_right_radius: StyleLength,
}

impl BorderData {
    fn serialize(&self, w: &mut NetworkWriter, initial: bool) {
        w.write_u64(self.dirty);
        let mut nullable = 0u64;
        write_value_group(
            w,
            initial,
            self.dirty,
            &mut nullable,
            &[
                (1, self.top_color),
                (2, self.bottom_color),
                (4, self.left_color),
                (8, self.right_color),
            ],
            write_style_color,
            style_color_is_null,
        );
        write_value_group(
            w,
            initial,
            self.dirty,
            &mut nullable,
            &[
                (16, self.top_width),
                (32, self.bottom_width),
                (64, self.left_width),
                (128, self.right_width),
            ],
            write_style_float,
            style_float_is_null,
        );
        write_value_group(
            w,
            initial,
            self.dirty,
            &mut nullable,
            &[
                (256, self.top_left_radius),
                (512, self.top_right_radius),
                (1024, self.bottom_left_radius),
                (2048, self.bottom_right_radius),
            ],
            write_style_length,
            style_length_is_null,
        );
        w.write_u64(nullable);
    }
}

/// `AlignData` (parent bit 4096): direct `JustifyContent` (bit 2), then the
/// deduplicated `Align` group (items 1, self 4, content 8).
#[derive(Clone, Debug, Default)]
pub struct AlignData {
    pub dirty: u64,
    pub notnull: u64,
    pub align_items: StyleEnum,
    pub justify_content: StyleEnum,
    pub align_self: StyleEnum,
    pub align_content: StyleEnum,
}

impl AlignData {
    fn serialize(&self, w: &mut NetworkWriter, initial: bool) {
        w.write_u64(self.dirty);
        let mut nullable = 0u64;
        if direct_included(initial, self.dirty, 2) {
            write_style_enum(w, self.justify_content);
        }
        write_value_group(
            w,
            initial,
            self.dirty,
            &mut nullable,
            &[
                (1, self.align_items),
                (4, self.align_self),
                (8, self.align_content),
            ],
            write_style_enum,
            style_enum_is_null,
        );
        w.write_u64(nullable);
    }
}

/// `BackgroundData` (parent bit 4): a single direct color, bit 1.
#[derive(Clone, Debug, Default)]
pub struct BackgroundData {
    pub dirty: u64,
    pub notnull: u64,
    pub color: StyleColor,
}

impl BackgroundData {
    fn serialize(&self, w: &mut NetworkWriter, initial: bool) {
        w.write_u64(self.dirty);
        if direct_included(initial, self.dirty, 1) {
            write_style_color(w, self.color);
        }
        w.write_u64(0);
    }
}

/// `DisplayData` (parent bit 8): direct fields, bits 1/2/4/8 in this order.
#[derive(Clone, Debug, Default)]
pub struct DisplayData {
    pub dirty: u64,
    pub notnull: u64,
    pub opacity: StyleFloat,
    pub display: StyleEnum,
    pub visibility: StyleEnum,
    pub overflow: StyleEnum,
}

impl DisplayData {
    fn serialize(&self, w: &mut NetworkWriter, initial: bool) {
        w.write_u64(self.dirty);
        if direct_included(initial, self.dirty, 1) {
            write_style_float(w, self.opacity);
        }
        if direct_included(initial, self.dirty, 2) {
            write_style_enum(w, self.display);
        }
        if direct_included(initial, self.dirty, 4) {
            write_style_enum(w, self.visibility);
        }
        if direct_included(initial, self.dirty, 8) {
            write_style_enum(w, self.overflow);
        }
        w.write_u64(0);
    }
}

/// `FlexData` (parent bit 16): direct basis (1), float group (2, 4), direct
/// direction (8) and wrap (16).
#[derive(Clone, Debug, Default)]
pub struct FlexData {
    pub dirty: u64,
    pub notnull: u64,
    pub basis: StyleLength,
    pub shrink: StyleFloat,
    pub grow: StyleFloat,
    pub direction: StyleEnum,
    pub wrap: StyleEnum,
}

impl FlexData {
    fn serialize(&self, w: &mut NetworkWriter, initial: bool) {
        w.write_u64(self.dirty);
        let mut nullable = 0u64;
        if direct_included(initial, self.dirty, 1) {
            write_style_length(w, self.basis);
        }
        write_value_group(
            w,
            initial,
            self.dirty,
            &mut nullable,
            &[(2, self.shrink), (4, self.grow)],
            write_style_float,
            style_float_is_null,
        );
        if direct_included(initial, self.dirty, 8) {
            write_style_enum(w, self.direction);
        }
        if direct_included(initial, self.dirty, 16) {
            write_style_enum(w, self.wrap);
        }
        w.write_u64(nullable);
    }
}

/// `PositionData` (parent bit 32): direct position enum (1), then the length
/// group top/bottom/left/right (2/4/8/16).
#[derive(Clone, Debug, Default)]
pub struct PositionData {
    pub dirty: u64,
    pub notnull: u64,
    pub position: StyleEnum,
    pub top: StyleLength,
    pub bottom: StyleLength,
    pub left: StyleLength,
    pub right: StyleLength,
}

impl PositionData {
    fn serialize(&self, w: &mut NetworkWriter, initial: bool) {
        w.write_u64(self.dirty);
        let mut nullable = 0u64;
        if direct_included(initial, self.dirty, 1) {
            write_style_enum(w, self.position);
        }
        write_value_group(
            w,
            initial,
            self.dirty,
            &mut nullable,
            &[
                (2, self.top),
                (4, self.bottom),
                (8, self.left),
                (16, self.right),
            ],
            write_style_length,
            style_length_is_null,
        );
        w.write_u64(nullable);
    }
}

/// `SizeData` (parent bit 64): one length group, bits 1..32.
#[derive(Clone, Debug, Default)]
pub struct SizeData {
    pub dirty: u64,
    pub notnull: u64,
    pub width: StyleLength,
    pub height: StyleLength,
    pub min_width: StyleLength,
    pub min_height: StyleLength,
    pub max_width: StyleLength,
    pub max_height: StyleLength,
}

impl SizeData {
    fn serialize(&self, w: &mut NetworkWriter, initial: bool) {
        w.write_u64(self.dirty);
        let mut nullable = 0u64;
        write_value_group(
            w,
            initial,
            self.dirty,
            &mut nullable,
            &[
                (1, self.width),
                (2, self.height),
                (4, self.min_width),
                (8, self.min_height),
                (16, self.max_width),
                (32, self.max_height),
            ],
            write_style_length,
            style_length_is_null,
        );
        w.write_u64(nullable);
    }
}

/// `SpacingData` (parent bit 128): one length group, margins then paddings,
/// bits 1..128.
#[derive(Clone, Debug, Default)]
pub struct SpacingData {
    pub dirty: u64,
    pub notnull: u64,
    pub margin_top: StyleLength,
    pub margin_bottom: StyleLength,
    pub margin_left: StyleLength,
    pub margin_right: StyleLength,
    pub padding_top: StyleLength,
    pub padding_bottom: StyleLength,
    pub padding_left: StyleLength,
    pub padding_right: StyleLength,
}

impl SpacingData {
    fn serialize(&self, w: &mut NetworkWriter, initial: bool) {
        w.write_u64(self.dirty);
        let mut nullable = 0u64;
        write_value_group(
            w,
            initial,
            self.dirty,
            &mut nullable,
            &[
                (1, self.margin_top),
                (2, self.margin_bottom),
                (4, self.margin_left),
                (8, self.margin_right),
                (16, self.padding_top),
                (32, self.padding_bottom),
                (64, self.padding_left),
                (128, self.padding_right),
            ],
            write_style_length,
            style_length_is_null,
        );
        w.write_u64(nullable);
    }
}

/// `TransformData` (parent bit 256): direct fields, bits 1/2/4/8.
#[derive(Clone, Debug, Default)]
pub struct TransformData {
    pub dirty: u64,
    pub notnull: u64,
    pub transform_origin: StyleTranslate,
    pub translate: StyleTranslate,
    pub scale: StyleScale,
    pub rotate: StyleRotate,
}

impl TransformData {
    fn serialize(&self, w: &mut NetworkWriter, initial: bool) {
        w.write_u64(self.dirty);
        if direct_included(initial, self.dirty, 1) {
            write_style_translate(w, self.transform_origin);
        }
        if direct_included(initial, self.dirty, 2) {
            write_style_translate(w, self.translate);
        }
        if direct_included(initial, self.dirty, 4) {
            write_style_scale(w, self.scale);
        }
        if direct_included(initial, self.dirty, 8) {
            write_style_rotate(w, self.rotate);
        }
        w.write_u64(0);
    }
}

/// `TextData` (parent bit 512): font byte (1, always not-nullable), direct
/// enums (2/4/8/16), length group (32/64/128/256), color group (1024/2048),
/// text shadow (4096). `OutlineWidth` (bit 512) is tracked but — as in the
/// native `Serialize` — never written to the wire.
#[derive(Clone, Debug, Default)]
pub struct TextData {
    pub dirty: u64,
    pub notnull: u64,
    pub font: u8,
    pub font_style: StyleEnum,
    pub align: StyleEnum,
    pub wrap: StyleEnum,
    pub overflow: StyleEnum,
    pub font_size: StyleLength,
    pub letter_spacing: StyleLength,
    pub word_spacing: StyleLength,
    pub paragraph_spacing: StyleLength,
    pub outline_width: StyleFloat,
    pub color: StyleColor,
    pub outline_color: StyleColor,
    pub text_shadow: StyleTextShadow,
}

impl TextData {
    fn serialize(&self, w: &mut NetworkWriter, initial: bool) {
        w.write_u64(self.dirty);
        let mut nullable = 0u64;
        if direct_included(initial, self.dirty, 1) {
            w.write_u8(self.font);
        }
        if direct_included(initial, self.dirty, 2) {
            write_style_enum(w, self.font_style);
        }
        if direct_included(initial, self.dirty, 4) {
            write_style_enum(w, self.align);
        }
        if direct_included(initial, self.dirty, 8) {
            write_style_enum(w, self.wrap);
        }
        if direct_included(initial, self.dirty, 16) {
            write_style_enum(w, self.overflow);
        }
        write_value_group(
            w,
            initial,
            self.dirty,
            &mut nullable,
            &[
                (32, self.font_size),
                (64, self.letter_spacing),
                (128, self.word_spacing),
                (256, self.paragraph_spacing),
            ],
            write_style_length,
            style_length_is_null,
        );
        write_value_group(
            w,
            initial,
            self.dirty,
            &mut nullable,
            &[(1024, self.color), (2048, self.outline_color)],
            write_style_color,
            style_color_is_null,
        );
        if direct_included(initial, self.dirty, 4096) {
            write_style_text_shadow(w, self.text_shadow);
        }
        w.write_u64(nullable);
    }
}

// ---------------------------------------------------------------------------
// Element tree (`Element<T>`).
// ---------------------------------------------------------------------------

/// The three concrete element kinds (`DefinedConstructors` order).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ElementKind {
    /// `DisplayCanvas` (type 0): root of a canvas tree.
    Canvas {
        sort_order: Option<i32>,
        default_visible: u8,
    },
    /// `DisplayElement` (type 1).
    #[default]
    Plain,
    /// `DisplayText` (type 2).
    Text { content: Option<String> },
}

/// One node of a canvas element tree. Fields are public so a future consumer
/// can build trees directly; the `set_*` methods keep the native dirty/not-null
/// bookkeeping (including the per-group not-nullable conditions, which differ
/// between groups in the native setters and are part of the wire format).
#[derive(Clone, Debug, Default)]
pub struct Element {
    pub id: Option<i32>,
    pub kind: ElementKind,
    pub border: BorderData,
    pub align: AlignData,
    pub background: BackgroundData,
    pub display: DisplayData,
    pub flex: FlexData,
    pub position: PositionData,
    pub size: SizeData,
    pub spacing: SpacingData,
    pub transform: TransformData,
    pub text: TextData,
    pub children: Vec<Element>,
    dirty: u64,
    notnull: u64,
}

impl Element {
    pub fn new(kind: ElementKind) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }

    pub fn type_id(&self) -> u8 {
        match self.kind {
            ElementKind::Canvas { .. } => TYPE_CANVAS,
            ElementKind::Plain => TYPE_ELEMENT,
            ElementKind::Text { .. } => TYPE_TEXT,
        }
    }

    /// `Element.Id` setter: dirty always, not-nullable iff a value is present.
    pub fn set_id(&mut self, id: Option<i32>) {
        self.id = id;
        self.dirty |= BIT_ID;
        if id.is_some() {
            self.notnull |= BIT_ID;
        } else {
            self.notnull &= !BIT_ID;
        }
    }

    /// `DisplayCanvas.SortOrder` setter (canvas roots only).
    pub fn set_sort_order(&mut self, sort_order: Option<i32>) {
        if let ElementKind::Canvas {
            sort_order: slot, ..
        } = &mut self.kind
        {
            *slot = sort_order;
        }
        self.dirty |= BIT_SORT_ORDER_OR_CONTENT;
        if sort_order.is_some() {
            self.notnull |= BIT_SORT_ORDER_OR_CONTENT;
        } else {
            self.notnull &= !BIT_SORT_ORDER_OR_CONTENT;
        }
    }

    /// `DisplayText.Content` setter (text elements only): not-nullable iff the
    /// content is non-empty.
    pub fn set_content(&mut self, content: Option<String>) {
        let notnull = content.as_deref().is_some_and(|s| !s.is_empty());
        if let ElementKind::Text { content: slot } = &mut self.kind {
            *slot = content;
        }
        self.dirty |= BIT_SORT_ORDER_OR_CONTENT;
        if notnull {
            self.notnull |= BIT_SORT_ORDER_OR_CONTENT;
        } else {
            self.notnull &= !BIT_SORT_ORDER_OR_CONTENT;
        }
    }

    /// `DirtyDataBase.SetDirty` parent half: `Parent.SetDirty(DirtyParentBit,
    /// true, IsModified)` where `IsModified` is "group has a not-nullable field,
    /// or any dirty field".
    fn mark_parent(&mut self, parent_bit: u64, group_dirty: u64, group_notnull: u64) {
        self.dirty |= parent_bit;
        if group_notnull != 0 || group_dirty != 0 {
            self.notnull |= parent_bit;
        } else {
            self.notnull &= !parent_bit;
        }
    }

    // -- Border (parent bit 2; not-nullable iff keyword == Undefined) --
    pub fn set_border_top_color(&mut self, v: StyleColor) {
        self.border.top_color = v;
        group_touch(
            &mut self.border.dirty,
            &mut self.border.notnull,
            1,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_BORDER, self.border.dirty, self.border.notnull);
    }
    pub fn set_border_bottom_color(&mut self, v: StyleColor) {
        self.border.bottom_color = v;
        group_touch(
            &mut self.border.dirty,
            &mut self.border.notnull,
            2,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_BORDER, self.border.dirty, self.border.notnull);
    }
    pub fn set_border_left_color(&mut self, v: StyleColor) {
        self.border.left_color = v;
        group_touch(
            &mut self.border.dirty,
            &mut self.border.notnull,
            4,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_BORDER, self.border.dirty, self.border.notnull);
    }
    pub fn set_border_right_color(&mut self, v: StyleColor) {
        self.border.right_color = v;
        group_touch(
            &mut self.border.dirty,
            &mut self.border.notnull,
            8,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_BORDER, self.border.dirty, self.border.notnull);
    }
    pub fn set_border_top_width(&mut self, v: StyleFloat) {
        self.border.top_width = v;
        group_touch(
            &mut self.border.dirty,
            &mut self.border.notnull,
            16,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_BORDER, self.border.dirty, self.border.notnull);
    }
    pub fn set_border_bottom_width(&mut self, v: StyleFloat) {
        self.border.bottom_width = v;
        group_touch(
            &mut self.border.dirty,
            &mut self.border.notnull,
            32,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_BORDER, self.border.dirty, self.border.notnull);
    }
    pub fn set_border_left_width(&mut self, v: StyleFloat) {
        self.border.left_width = v;
        group_touch(
            &mut self.border.dirty,
            &mut self.border.notnull,
            64,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_BORDER, self.border.dirty, self.border.notnull);
    }
    pub fn set_border_right_width(&mut self, v: StyleFloat) {
        self.border.right_width = v;
        group_touch(
            &mut self.border.dirty,
            &mut self.border.notnull,
            128,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_BORDER, self.border.dirty, self.border.notnull);
    }
    pub fn set_border_top_left_radius(&mut self, v: StyleLength) {
        self.border.top_left_radius = v;
        group_touch(
            &mut self.border.dirty,
            &mut self.border.notnull,
            256,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_BORDER, self.border.dirty, self.border.notnull);
    }
    pub fn set_border_top_right_radius(&mut self, v: StyleLength) {
        self.border.top_right_radius = v;
        group_touch(
            &mut self.border.dirty,
            &mut self.border.notnull,
            512,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_BORDER, self.border.dirty, self.border.notnull);
    }
    pub fn set_border_bottom_left_radius(&mut self, v: StyleLength) {
        self.border.bottom_left_radius = v;
        group_touch(
            &mut self.border.dirty,
            &mut self.border.notnull,
            1024,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_BORDER, self.border.dirty, self.border.notnull);
    }
    pub fn set_border_bottom_right_radius(&mut self, v: StyleLength) {
        self.border.bottom_right_radius = v;
        group_touch(
            &mut self.border.dirty,
            &mut self.border.notnull,
            2048,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_BORDER, self.border.dirty, self.border.notnull);
    }

    // -- Align (parent bit 4096; not-nullable iff keyword == Undefined) --
    pub fn set_align_items(&mut self, v: StyleEnum) {
        self.align.align_items = v;
        group_touch(
            &mut self.align.dirty,
            &mut self.align.notnull,
            1,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_ALIGN, self.align.dirty, self.align.notnull);
    }
    pub fn set_align_justify_content(&mut self, v: StyleEnum) {
        self.align.justify_content = v;
        group_touch(
            &mut self.align.dirty,
            &mut self.align.notnull,
            2,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_ALIGN, self.align.dirty, self.align.notnull);
    }
    pub fn set_align_align_self(&mut self, v: StyleEnum) {
        self.align.align_self = v;
        group_touch(
            &mut self.align.dirty,
            &mut self.align.notnull,
            4,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_ALIGN, self.align.dirty, self.align.notnull);
    }
    pub fn set_align_align_content(&mut self, v: StyleEnum) {
        self.align.align_content = v;
        group_touch(
            &mut self.align.dirty,
            &mut self.align.notnull,
            8,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_ALIGN, self.align.dirty, self.align.notnull);
    }

    // -- Background (parent bit 4; not-nullable iff keyword == Undefined) --
    pub fn set_background_color(&mut self, v: StyleColor) {
        self.background.color = v;
        group_touch(
            &mut self.background.dirty,
            &mut self.background.notnull,
            1,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(
            BIT_BACKGROUND,
            self.background.dirty,
            self.background.notnull,
        );
    }

    // -- Display (parent bit 8; not-nullable iff keyword == Undefined) --
    pub fn set_display_opacity(&mut self, v: StyleFloat) {
        self.display.opacity = v;
        group_touch(
            &mut self.display.dirty,
            &mut self.display.notnull,
            1,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_DISPLAY, self.display.dirty, self.display.notnull);
    }
    pub fn set_display_display(&mut self, v: StyleEnum) {
        self.display.display = v;
        group_touch(
            &mut self.display.dirty,
            &mut self.display.notnull,
            2,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_DISPLAY, self.display.dirty, self.display.notnull);
    }
    pub fn set_display_visibility(&mut self, v: StyleEnum) {
        self.display.visibility = v;
        group_touch(
            &mut self.display.dirty,
            &mut self.display.notnull,
            4,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_DISPLAY, self.display.dirty, self.display.notnull);
    }
    pub fn set_display_overflow(&mut self, v: StyleEnum) {
        self.display.overflow = v;
        group_touch(
            &mut self.display.dirty,
            &mut self.display.notnull,
            8,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_DISPLAY, self.display.dirty, self.display.notnull);
    }

    // -- Flex (parent bit 16; not-nullable iff keyword == Undefined) --
    pub fn set_flex_basis(&mut self, v: StyleLength) {
        self.flex.basis = v;
        group_touch(
            &mut self.flex.dirty,
            &mut self.flex.notnull,
            1,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_FLEX, self.flex.dirty, self.flex.notnull);
    }
    pub fn set_flex_shrink(&mut self, v: StyleFloat) {
        self.flex.shrink = v;
        group_touch(
            &mut self.flex.dirty,
            &mut self.flex.notnull,
            2,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_FLEX, self.flex.dirty, self.flex.notnull);
    }
    pub fn set_flex_grow(&mut self, v: StyleFloat) {
        self.flex.grow = v;
        group_touch(
            &mut self.flex.dirty,
            &mut self.flex.notnull,
            4,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_FLEX, self.flex.dirty, self.flex.notnull);
    }
    pub fn set_flex_direction(&mut self, v: StyleEnum) {
        self.flex.direction = v;
        group_touch(
            &mut self.flex.dirty,
            &mut self.flex.notnull,
            8,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_FLEX, self.flex.dirty, self.flex.notnull);
    }
    pub fn set_flex_wrap(&mut self, v: StyleEnum) {
        self.flex.wrap = v;
        group_touch(
            &mut self.flex.dirty,
            &mut self.flex.notnull,
            16,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_FLEX, self.flex.dirty, self.flex.notnull);
    }

    // -- Position (parent bit 32; not-nullable iff keyword == Undefined) --
    pub fn set_position_position(&mut self, v: StyleEnum) {
        self.position.position = v;
        group_touch(
            &mut self.position.dirty,
            &mut self.position.notnull,
            1,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_POSITION, self.position.dirty, self.position.notnull);
    }
    pub fn set_position_top(&mut self, v: StyleLength) {
        self.position.top = v;
        group_touch(
            &mut self.position.dirty,
            &mut self.position.notnull,
            2,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_POSITION, self.position.dirty, self.position.notnull);
    }
    pub fn set_position_bottom(&mut self, v: StyleLength) {
        self.position.bottom = v;
        group_touch(
            &mut self.position.dirty,
            &mut self.position.notnull,
            4,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_POSITION, self.position.dirty, self.position.notnull);
    }
    pub fn set_position_left(&mut self, v: StyleLength) {
        self.position.left = v;
        group_touch(
            &mut self.position.dirty,
            &mut self.position.notnull,
            8,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_POSITION, self.position.dirty, self.position.notnull);
    }
    pub fn set_position_right(&mut self, v: StyleLength) {
        self.position.right = v;
        group_touch(
            &mut self.position.dirty,
            &mut self.position.notnull,
            16,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_POSITION, self.position.dirty, self.position.notnull);
    }

    // -- Size (parent bit 64; not-nullable iff keyword == Undefined) --
    pub fn set_size_width(&mut self, v: StyleLength) {
        self.size.width = v;
        group_touch(
            &mut self.size.dirty,
            &mut self.size.notnull,
            1,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SIZE, self.size.dirty, self.size.notnull);
    }
    pub fn set_size_height(&mut self, v: StyleLength) {
        self.size.height = v;
        group_touch(
            &mut self.size.dirty,
            &mut self.size.notnull,
            2,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SIZE, self.size.dirty, self.size.notnull);
    }
    pub fn set_size_min_width(&mut self, v: StyleLength) {
        self.size.min_width = v;
        group_touch(
            &mut self.size.dirty,
            &mut self.size.notnull,
            4,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SIZE, self.size.dirty, self.size.notnull);
    }
    pub fn set_size_min_height(&mut self, v: StyleLength) {
        self.size.min_height = v;
        group_touch(
            &mut self.size.dirty,
            &mut self.size.notnull,
            8,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SIZE, self.size.dirty, self.size.notnull);
    }
    pub fn set_size_max_width(&mut self, v: StyleLength) {
        self.size.max_width = v;
        group_touch(
            &mut self.size.dirty,
            &mut self.size.notnull,
            16,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SIZE, self.size.dirty, self.size.notnull);
    }
    pub fn set_size_max_height(&mut self, v: StyleLength) {
        self.size.max_height = v;
        group_touch(
            &mut self.size.dirty,
            &mut self.size.notnull,
            32,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SIZE, self.size.dirty, self.size.notnull);
    }

    // -- Spacing (parent bit 128; not-nullable iff keyword == Undefined) --
    pub fn set_spacing_margin_top(&mut self, v: StyleLength) {
        self.spacing.margin_top = v;
        group_touch(
            &mut self.spacing.dirty,
            &mut self.spacing.notnull,
            1,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SPACING, self.spacing.dirty, self.spacing.notnull);
    }
    pub fn set_spacing_margin_bottom(&mut self, v: StyleLength) {
        self.spacing.margin_bottom = v;
        group_touch(
            &mut self.spacing.dirty,
            &mut self.spacing.notnull,
            2,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SPACING, self.spacing.dirty, self.spacing.notnull);
    }
    pub fn set_spacing_margin_left(&mut self, v: StyleLength) {
        self.spacing.margin_left = v;
        group_touch(
            &mut self.spacing.dirty,
            &mut self.spacing.notnull,
            4,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SPACING, self.spacing.dirty, self.spacing.notnull);
    }
    pub fn set_spacing_margin_right(&mut self, v: StyleLength) {
        self.spacing.margin_right = v;
        group_touch(
            &mut self.spacing.dirty,
            &mut self.spacing.notnull,
            8,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SPACING, self.spacing.dirty, self.spacing.notnull);
    }
    pub fn set_spacing_padding_top(&mut self, v: StyleLength) {
        self.spacing.padding_top = v;
        group_touch(
            &mut self.spacing.dirty,
            &mut self.spacing.notnull,
            16,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SPACING, self.spacing.dirty, self.spacing.notnull);
    }
    pub fn set_spacing_padding_bottom(&mut self, v: StyleLength) {
        self.spacing.padding_bottom = v;
        group_touch(
            &mut self.spacing.dirty,
            &mut self.spacing.notnull,
            32,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SPACING, self.spacing.dirty, self.spacing.notnull);
    }
    pub fn set_spacing_padding_left(&mut self, v: StyleLength) {
        self.spacing.padding_left = v;
        group_touch(
            &mut self.spacing.dirty,
            &mut self.spacing.notnull,
            64,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SPACING, self.spacing.dirty, self.spacing.notnull);
    }
    pub fn set_spacing_padding_right(&mut self, v: StyleLength) {
        self.spacing.padding_right = v;
        group_touch(
            &mut self.spacing.dirty,
            &mut self.spacing.notnull,
            128,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_SPACING, self.spacing.dirty, self.spacing.notnull);
    }

    // -- Transform (parent bit 256). Native quirk: origin/translate mark
    //    not-nullable on keyword == Null, scale/rotate on == Undefined. --
    pub fn set_transform_origin(&mut self, v: StyleTranslate) {
        self.transform.transform_origin = v;
        group_touch(
            &mut self.transform.dirty,
            &mut self.transform.notnull,
            1,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TRANSFORM, self.transform.dirty, self.transform.notnull);
    }
    pub fn set_transform_translate(&mut self, v: StyleTranslate) {
        self.transform.translate = v;
        group_touch(
            &mut self.transform.dirty,
            &mut self.transform.notnull,
            2,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TRANSFORM, self.transform.dirty, self.transform.notnull);
    }
    pub fn set_transform_scale(&mut self, v: StyleScale) {
        self.transform.scale = v;
        group_touch(
            &mut self.transform.dirty,
            &mut self.transform.notnull,
            4,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_TRANSFORM, self.transform.dirty, self.transform.notnull);
    }
    pub fn set_transform_rotate(&mut self, v: StyleRotate) {
        self.transform.rotate = v;
        group_touch(
            &mut self.transform.dirty,
            &mut self.transform.notnull,
            8,
            v.keyword == KW_UNDEFINED,
        );
        self.mark_parent(BIT_TRANSFORM, self.transform.dirty, self.transform.notnull);
    }

    // -- Text (parent bit 512). Native quirk: every setter except Font marks
    //    not-nullable on keyword == Null; Font is always not-nullable. --
    pub fn set_text_font(&mut self, v: u8) {
        self.text.font = v;
        group_touch(&mut self.text.dirty, &mut self.text.notnull, 1, true);
        self.mark_parent(BIT_TEXT, self.text.dirty, self.text.notnull);
    }
    pub fn set_text_font_style(&mut self, v: StyleEnum) {
        self.text.font_style = v;
        group_touch(
            &mut self.text.dirty,
            &mut self.text.notnull,
            2,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TEXT, self.text.dirty, self.text.notnull);
    }
    pub fn set_text_align(&mut self, v: StyleEnum) {
        self.text.align = v;
        group_touch(
            &mut self.text.dirty,
            &mut self.text.notnull,
            4,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TEXT, self.text.dirty, self.text.notnull);
    }
    pub fn set_text_wrap(&mut self, v: StyleEnum) {
        self.text.wrap = v;
        group_touch(
            &mut self.text.dirty,
            &mut self.text.notnull,
            8,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TEXT, self.text.dirty, self.text.notnull);
    }
    pub fn set_text_overflow(&mut self, v: StyleEnum) {
        self.text.overflow = v;
        group_touch(
            &mut self.text.dirty,
            &mut self.text.notnull,
            16,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TEXT, self.text.dirty, self.text.notnull);
    }
    pub fn set_text_font_size(&mut self, v: StyleLength) {
        self.text.font_size = v;
        group_touch(
            &mut self.text.dirty,
            &mut self.text.notnull,
            32,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TEXT, self.text.dirty, self.text.notnull);
    }
    pub fn set_text_letter_spacing(&mut self, v: StyleLength) {
        self.text.letter_spacing = v;
        group_touch(
            &mut self.text.dirty,
            &mut self.text.notnull,
            64,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TEXT, self.text.dirty, self.text.notnull);
    }
    pub fn set_text_word_spacing(&mut self, v: StyleLength) {
        self.text.word_spacing = v;
        group_touch(
            &mut self.text.dirty,
            &mut self.text.notnull,
            128,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TEXT, self.text.dirty, self.text.notnull);
    }
    pub fn set_text_paragraph_spacing(&mut self, v: StyleLength) {
        self.text.paragraph_spacing = v;
        group_touch(
            &mut self.text.dirty,
            &mut self.text.notnull,
            256,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TEXT, self.text.dirty, self.text.notnull);
    }
    pub fn set_text_outline_width(&mut self, v: StyleFloat) {
        self.text.outline_width = v;
        group_touch(
            &mut self.text.dirty,
            &mut self.text.notnull,
            512,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TEXT, self.text.dirty, self.text.notnull);
    }
    pub fn set_text_color(&mut self, v: StyleColor) {
        self.text.color = v;
        group_touch(
            &mut self.text.dirty,
            &mut self.text.notnull,
            1024,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TEXT, self.text.dirty, self.text.notnull);
    }
    pub fn set_text_outline_color(&mut self, v: StyleColor) {
        self.text.outline_color = v;
        group_touch(
            &mut self.text.dirty,
            &mut self.text.notnull,
            2048,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TEXT, self.text.dirty, self.text.notnull);
    }
    pub fn set_text_shadow(&mut self, v: StyleTextShadow) {
        self.text.text_shadow = v;
        group_touch(
            &mut self.text.dirty,
            &mut self.text.notnull,
            4096,
            v.keyword == KW_NULL,
        );
        self.mark_parent(BIT_TEXT, self.text.dirty, self.text.notnull);
    }
}

/// `Element.InternalSerialize` (`WriteDefaults` + `Serialize`).
fn write_element(w: &mut NetworkWriter, el: &Element, initial: bool) {
    // WriteDefaults.
    w.write_u8(el.type_id());
    w.write_u64(el.notnull);
    if initial {
        w.write_i32(el.children.len() as i32);
        for child in &el.children {
            write_element(w, child, true);
        }
    } else {
        w.write_u64(el.dirty);
    }

    // Serialize: id, then groups in native order.
    let included = |bit: u64| {
        if initial {
            el.notnull & bit != 0
        } else {
            el.dirty & bit != 0 && el.notnull & bit != 0
        }
    };
    if included(BIT_ID) {
        // The bit is only ever set together with a value (see `set_id`).
        w.write_i32(el.id.unwrap_or(0));
    }
    if included(BIT_BORDER) {
        el.border.serialize(w, initial);
    }
    if included(BIT_ALIGN) {
        el.align.serialize(w, initial);
    }
    if included(BIT_BACKGROUND) {
        el.background.serialize(w, initial);
    }
    if included(BIT_DISPLAY) {
        el.display.serialize(w, initial);
    }
    if included(BIT_FLEX) {
        el.flex.serialize(w, initial);
    }
    if included(BIT_POSITION) {
        el.position.serialize(w, initial);
    }
    if included(BIT_SIZE) {
        el.size.serialize(w, initial);
    }
    if included(BIT_SPACING) {
        el.spacing.serialize(w, initial);
    }
    if included(BIT_TRANSFORM) {
        el.transform.serialize(w, initial);
    }
    if included(BIT_TEXT) {
        el.text.serialize(w, initial);
    }

    // Subclass tail.
    match &el.kind {
        ElementKind::Canvas {
            sort_order,
            default_visible,
        } => {
            if initial {
                w.write_u8(*default_visible);
                if el.notnull & BIT_SORT_ORDER_OR_CONTENT != 0 {
                    w.write_i32(sort_order.unwrap_or(0));
                }
            } else if el.dirty & BIT_SORT_ORDER_OR_CONTENT != 0
                && el.notnull & BIT_SORT_ORDER_OR_CONTENT != 0
            {
                w.write_i32(sort_order.unwrap_or(0));
            }
        }
        ElementKind::Text { content } => {
            if initial {
                if el.notnull & BIT_SORT_ORDER_OR_CONTENT != 0 {
                    w.write_string(content.as_deref());
                }
            } else if el.dirty & BIT_SORT_ORDER_OR_CONTENT != 0
                && content.as_deref().is_some_and(|s| !s.is_empty())
            {
                w.write_string(content.as_deref());
            }
        }
        ElementKind::Plain => {}
    }
}

/// `ConstructCanvasMessage` payload (`DisplayCanvas.SpawnToObservers`:
/// `InternalSerialize(initial: true)` of the canvas root).
pub fn construct_payload(root: &Element) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    write_element(&mut w, root, true);
    w.into_bytes()
}

/// `AddElementMessage` payload (`Element.AddElementToObservers`): root id,
/// parent id, then `WriteElement` = `InternalSerialize(initial: false)`.
pub fn add_payload(root_id: i32, parent_id: i32, element: &Element) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_i32(root_id).write_i32(parent_id);
    write_element(&mut w, element, false);
    w.into_bytes()
}

fn find_element_mut(el: &mut Element, id: i32) -> Option<&mut Element> {
    if el.id == Some(id) {
        return Some(el);
    }
    for child in &mut el.children {
        if let Some(found) = find_element_mut(child, id) {
            return Some(found);
        }
    }
    None
}

fn detach_element(el: &mut Element, id: i32) -> Option<Element> {
    for index in 0..el.children.len() {
        if el.children[index].id == Some(id) {
            return Some(el.children.remove(index));
        }
        if let Some(detached) = detach_element(&mut el.children[index], id) {
            return Some(detached);
        }
    }
    None
}

/// `Element.CheckChanges` walk: appends `int id + InternalSerialize(false)` for
/// every dirty element with an id, then resets only the element-level dirty bits
/// (group dirty bits are never reset by the native flush — replicated).
fn collect_updates(el: &mut Element, out: &mut Vec<u8>, count: &mut usize) {
    if el.dirty != 0
        && let Some(id) = el.id
    {
        let mut entry = NetworkWriter::new();
        entry.write_i32(id);
        write_element(&mut entry, el, false);
        out.extend_from_slice(entry.as_bytes());
        *count += 1;
        el.dirty = 0;
    }
    for child in &mut el.children {
        collect_updates(child, out, count);
    }
}

// ---------------------------------------------------------------------------
// Id generation and server canvas registry (`DisplayKitManager` server side).
// ---------------------------------------------------------------------------

/// `DisplayKit.RecyclableIdGenerator`: ids come from the free queue once it
/// holds at least 16 entries (`MinQueue`), otherwise from the auto-increment.
#[derive(Clone, Debug, Default)]
pub struct RecyclableIdGenerator {
    free: VecDeque<i32>,
    auto_increment: i32,
}

impl RecyclableIdGenerator {
    const MIN_QUEUE: usize = 16;

    pub fn generate(&mut self, use_min_queue: bool, ignore_id: i32) -> i32 {
        let threshold = if use_min_queue { Self::MIN_QUEUE } else { 0 };
        let mut id;
        loop {
            id = if self.free.len() < threshold {
                self.auto_increment += 1;
                self.auto_increment
            } else {
                // The queue is non-empty whenever len >= threshold > 0, and a
                // threshold of 0 with an empty queue cannot loop forever here
                // because the branch above then always increments.
                self.free.pop_front().unwrap_or_else(|| {
                    self.auto_increment += 1;
                    self.auto_increment
                })
            };
            if id != ignore_id {
                break;
            }
        }
        id
    }

    pub fn release(&mut self, id: i32) {
        if id > 0 {
            self.free.push_back(id);
        }
    }

    pub fn reset(&mut self) {
        self.free.clear();
        self.auto_increment = 0;
    }
}

/// `DisplayKit.Enums.ObserverStatus` (schema values 0/1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObserverStatus {
    /// Construct message sent, ack not yet received.
    Constructing,
    /// Client acked this canvas.
    Constructed,
}

/// One server canvas: the element tree root plus its observer states
/// (`DisplayCanvas.Observers`).
#[derive(Clone, Debug)]
pub struct Canvas {
    pub root: Element,
    pub observers: HashMap<ConnectionId, ObserverStatus>,
    pub globally_spawned: bool,
    idgen: RecyclableIdGenerator,
}

/// Per-observer payload fan-out returned by registry mutations.
pub type ObserverFanout = Vec<(ConnectionId, Vec<u8>)>;

/// Server-side canvas registry (`DisplayKitManager.ServerCanvases` plus the
/// global id generator). Payloads returned here exclude the message id; the
/// caller packs them with the registered message id, as the native writers do.
#[derive(Clone, Debug, Default)]
pub struct CanvasRegistry {
    canvases: HashMap<i32, Canvas>,
    idgen: RecyclableIdGenerator,
}

impl CanvasRegistry {
    /// `DisplayCanvas.Create()` (server): allocate an id, register, return it.
    pub fn create_canvas(&mut self) -> i32 {
        let id = self.idgen.generate(true, -1);
        let mut root = Element::new(ElementKind::Canvas {
            sort_order: None,
            default_visible: VIS_VISIBLE,
        });
        root.set_id(Some(id));
        self.canvases.insert(
            id,
            Canvas {
                root,
                observers: HashMap::new(),
                globally_spawned: false,
                idgen: RecyclableIdGenerator::default(),
            },
        );
        id
    }

    pub fn canvas(&self, canvas_id: i32) -> Option<&Canvas> {
        self.canvases.get(&canvas_id)
    }

    /// `DisplayCanvas.Spawn()`: mark globally spawned and send the construct
    /// payload to every listed connection that is not already an observer.
    pub fn spawn_all(
        &mut self,
        canvas_id: i32,
        connections: &[ConnectionId],
    ) -> Vec<(ConnectionId, Vec<u8>)> {
        let Some(canvas) = self.canvases.get_mut(&canvas_id) else {
            return Vec::new();
        };
        canvas.globally_spawned = true;
        let payload = construct_payload(&canvas.root);
        let mut out = Vec::new();
        for conn in connections {
            if !canvas.observers.contains_key(conn) {
                canvas.observers.insert(*conn, ObserverStatus::Constructing);
                out.push((*conn, payload.clone()));
            }
        }
        out
    }

    /// `DisplayCanvas.Spawn(connectionId)`: construct payload to one new observer.
    pub fn spawn_to(&mut self, canvas_id: i32, conn: ConnectionId) -> Option<Vec<u8>> {
        let canvas = self.canvases.get_mut(&canvas_id)?;
        if canvas.observers.contains_key(&conn) {
            return None;
        }
        canvas.observers.insert(conn, ObserverStatus::Constructing);
        Some(construct_payload(&canvas.root))
    }

    /// `DisplayCanvas.InternalPlayerCanvasConstructed`: only a connection that
    /// is already an observer of this exact canvas transitions to `Constructed`.
    /// Unknown or foreign canvas ids change nothing. Returns whether the ack
    /// matched a registered observer of this canvas.
    pub fn ack(&mut self, conn: ConnectionId, canvas_id: i32) -> bool {
        let Some(canvas) = self.canvases.get_mut(&canvas_id) else {
            return false;
        };
        let Some(status) = canvas.observers.get_mut(&conn) else {
            return false;
        };
        *status = ObserverStatus::Constructed;
        true
    }

    pub fn observer_status(&self, canvas_id: i32, conn: ConnectionId) -> Option<ObserverStatus> {
        self.canvases
            .get(&canvas_id)
            .and_then(|canvas| canvas.observers.get(&conn).copied())
    }

    /// `DisplayCanvas.OnPlayerDisconnected`: drop the connection everywhere.
    pub fn forget_connection(&mut self, conn: ConnectionId) {
        for canvas in self.canvases.values_mut() {
            canvas.observers.remove(&conn);
        }
    }

    /// `DisplayCanvas.SetVisibility`: globally to `Constructed` observers, or to
    /// one connection (only when that connection is `Constructed`).
    pub fn set_visibility(
        &self,
        canvas_id: i32,
        visible: bool,
        only: Option<ConnectionId>,
    ) -> Vec<(ConnectionId, Vec<u8>)> {
        let Some(canvas) = self.canvases.get(&canvas_id) else {
            return Vec::new();
        };
        let payload = write_canvas_visibility(canvas_id, visible);
        match only {
            Some(conn) => {
                if canvas.observers.get(&conn) == Some(&ObserverStatus::Constructed) {
                    vec![(conn, payload)]
                } else {
                    Vec::new()
                }
            }
            None => canvas
                .observers
                .iter()
                .filter(|(_, status)| **status == ObserverStatus::Constructed)
                .map(|(conn, _)| (*conn, payload.clone()))
                .collect(),
        }
    }

    /// `DisplayCanvas.Destroy()`: destroy payload to all observers, unregister,
    /// release the id. Returns the fan-out (payloads exclude the message id).
    pub fn destroy(&mut self, canvas_id: i32) -> Vec<(ConnectionId, Vec<u8>)> {
        let Some(canvas) = self.canvases.remove(&canvas_id) else {
            return Vec::new();
        };
        let payload = write_canvas_id(canvas_id);
        let out = canvas
            .observers
            .keys()
            .map(|conn| (*conn, payload.clone()))
            .collect();
        self.idgen.release(canvas_id);
        out
    }

    fn add_child(
        &mut self,
        canvas_id: i32,
        parent_id: i32,
        mut child: Element,
    ) -> Option<(i32, ObserverFanout)> {
        let canvas = self.canvases.get_mut(&canvas_id)?;
        let id = canvas.idgen.generate(true, canvas_id);
        child.set_id(Some(id));
        let parent = find_element_mut(&mut canvas.root, parent_id)?;
        parent.children.push(child);
        let element = parent.children.last().expect("just pushed");
        let out = if canvas.globally_spawned {
            let payload = add_payload(canvas_id, parent_id, element);
            canvas
                .observers
                .keys()
                .map(|conn| (*conn, payload.clone()))
                .collect()
        } else {
            Vec::new()
        };
        Some((id, out))
    }

    /// `Element.AddElement()` under `parent_id` in this canvas; when the canvas
    /// is globally spawned, the `AddElementMessage` fan-out is returned
    /// (`AddElementToObservers` in the native constructor).
    pub fn add_element(&mut self, canvas_id: i32, parent_id: i32) -> Option<(i32, ObserverFanout)> {
        self.add_child(canvas_id, parent_id, Element::new(ElementKind::Plain))
    }

    /// `Element.AddText(text)` under `parent_id` in this canvas.
    pub fn add_text(
        &mut self,
        canvas_id: i32,
        parent_id: i32,
        content: &str,
    ) -> Option<(i32, ObserverFanout)> {
        let mut child = Element::new(ElementKind::Text {
            content: Some(content.to_string()),
        });
        child.set_content(Some(content.to_string()));
        self.add_child(canvas_id, parent_id, child)
    }

    /// `Element.Remove()` of one element (its subtree is detached with it);
    /// the remove payload goes to all observers.
    pub fn remove_element(
        &mut self,
        canvas_id: i32,
        element_id: i32,
    ) -> Option<Vec<(ConnectionId, Vec<u8>)>> {
        let canvas = self.canvases.get_mut(&canvas_id)?;
        if canvas.root.id == Some(element_id) {
            // The native root is never removed through `Remove()`; refuse to
            // detach the canvas itself here (`Destroy` is the root path).
            return None;
        }
        detach_element(&mut canvas.root, element_id)?;
        let payload = remove_element_payload(canvas_id, element_id);
        Some(
            canvas
                .observers
                .keys()
                .map(|conn| (*conn, payload.clone()))
                .collect(),
        )
    }

    /// Mutably borrow any element of a canvas tree by id (root included) so a
    /// consumer can apply the `set_*` field setters.
    pub fn element_mut(&mut self, canvas_id: i32, element_id: i32) -> Option<&mut Element> {
        let canvas = self.canvases.get_mut(&canvas_id)?;
        find_element_mut(&mut canvas.root, element_id)
    }

    /// `DisplayCanvas.Update` flush: one `UpdateCanvasMessage` payload (canvas
    /// id, change count, entries) for the `Constructed` observers. Dirty state
    /// is consumed exactly as `CheckChanges` does; with no observers at all,
    /// nothing is collected and dirty state is kept.
    pub fn flush_updates(&mut self, canvas_id: i32) -> Vec<(ConnectionId, Vec<u8>)> {
        let Some(canvas) = self.canvases.get_mut(&canvas_id) else {
            return Vec::new();
        };
        if canvas.observers.is_empty() {
            return Vec::new();
        }
        let mut entries = Vec::new();
        let mut count = 0usize;
        collect_updates(&mut canvas.root, &mut entries, &mut count);
        if count == 0 {
            return Vec::new();
        }
        let mut w = NetworkWriter::new();
        w.write_i32(canvas_id).write_i32(count as i32);
        w.write_bytes(&entries);
        let payload = w.into_bytes();
        canvas
            .observers
            .iter()
            .filter(|(_, status)| **status == ObserverStatus::Constructed)
            .map(|(conn, _)| (*conn, payload.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Byte fixture (expected bytes derived from the 15.0 C# writers by hand).
    fn fixture(spec: &str) -> Vec<u8> {
        spec.split_whitespace()
            .map(|part| u8::from_str_radix(part, 16).expect("hex byte"))
            .collect()
    }

    #[test]
    fn simple_canvas_messages_round_trip() {
        assert_eq!(write_canvas_id(-7), (-7i32).to_le_bytes().to_vec());
        assert_eq!(read_canvas_id(&write_canvas_id(42)), Ok(42));
        assert!(read_canvas_id(&[1, 2, 3]).is_err());
        assert!(read_canvas_id(&[1, 2, 3, 4, 5]).is_err());

        let payload = write_canvas_visibility(9, true);
        assert_eq!(payload, [9, 0, 0, 0, 1]);
        assert_eq!(read_canvas_visibility(&payload), Ok((9, true)));
        assert_eq!(
            read_canvas_visibility(&write_canvas_visibility(-1, false)),
            Ok((-1, false))
        );
        assert!(read_canvas_visibility(&payload[..4]).is_err());
    }

    #[test]
    fn construct_empty_canvas_bytes() {
        let mut registry = CanvasRegistry::default();
        let canvas_id = registry.create_canvas();
        assert_eq!(canvas_id, 1);
        let out = registry.spawn_all(canvas_id, &[7]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, 7);
        // type 0 | notnull=1 | children=0 | id=1 | visibility=Visible(1)
        assert_eq!(
            out[0].1,
            fixture("00 01 00 00 00 00 00 00 00 00 00 00 00 01 00 00 00 01")
        );
        assert_eq!(
            registry.observer_status(canvas_id, 7),
            Some(ObserverStatus::Constructing)
        );
        // Already an observer: no resend.
        assert!(registry.spawn_all(canvas_id, &[7]).is_empty());
        assert!(registry.spawn_to(canvas_id, 7).is_none());
    }

    #[test]
    fn construct_canvas_with_text_bytes() {
        let mut registry = CanvasRegistry::default();
        let canvas_id = registry.create_canvas();
        let (text_id, fanout) = registry.add_text(canvas_id, canvas_id, "Hi").unwrap();
        // Per-canvas generator skips the root id: first child is 2.
        assert_eq!(text_id, 2);
        assert!(fanout.is_empty(), "not spawned yet: no Add fan-out");
        let payload = registry.spawn_to(canvas_id, 7).unwrap();
        // root: type0 notnull=1 count=1 | child: type2 notnull=1025 count=0 id=2
        // string "Hi" | root id=1 | visibility=1
        assert_eq!(
            payload,
            fixture(
                "00 01 00 00 00 00 00 00 00 01 00 00 00 \
                 02 01 04 00 00 00 00 00 00 00 00 00 00 02 00 00 00 03 00 48 69 \
                 01 00 00 00 01"
            )
        );
    }

    #[test]
    fn add_and_remove_element_bytes() {
        let mut registry = CanvasRegistry::default();
        let canvas_id = registry.create_canvas();
        assert_eq!(registry.spawn_all(canvas_id, &[7, 8]).len(), 2);
        let (element_id, fanout) = registry.add_element(canvas_id, canvas_id).unwrap();
        assert_eq!(element_id, 2);
        assert_eq!(fanout.len(), 2);
        // root id=1, parent id=1, element: type1 notnull=1 dirty=1 id=2
        let expected = fixture(
            "01 00 00 00 01 00 00 00 \
             01 01 00 00 00 00 00 00 00 01 00 00 00 00 00 00 00 02 00 00 00",
        );
        for (_, payload) in &fanout {
            assert_eq!(*payload, expected);
        }

        let fanout = registry.remove_element(canvas_id, element_id).unwrap();
        assert_eq!(fanout.len(), 2);
        for (_, payload) in &fanout {
            assert_eq!(*payload, fixture("01 00 00 00 02 00 00 00"));
        }
        assert!(registry.element_mut(canvas_id, element_id).is_none());
        assert!(registry.remove_element(canvas_id, element_id).is_none());
    }

    #[test]
    fn update_flush_bytes_and_constructed_only() {
        let mut registry = CanvasRegistry::default();
        let canvas_id = registry.create_canvas();
        let (text_id, _) = registry.add_text(canvas_id, canvas_id, "Hi").unwrap();
        registry
            .element_mut(canvas_id, text_id)
            .unwrap()
            .set_content(Some("Yo".to_string()));
        registry.spawn_to(canvas_id, 7).unwrap();
        // Still Constructing: flush consumes dirty state but sends nowhere
        // (native `Update` validates `Constructed` observers).
        assert!(registry.flush_updates(canvas_id).is_empty());

        // Fresh registry for the byte-exact Constructed flush.
        let mut registry = CanvasRegistry::default();
        let canvas_id = registry.create_canvas();
        let (text_id, _) = registry.add_text(canvas_id, canvas_id, "Hi").unwrap();
        registry
            .element_mut(canvas_id, text_id)
            .unwrap()
            .set_content(Some("Yo".to_string()));
        registry.spawn_to(canvas_id, 7).unwrap();
        assert!(registry.ack(7, canvas_id));
        let out = registry.flush_updates(canvas_id);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, 7);
        // canvas id=1, count=2 | root entry (id=1: type0 notnull=1 dirty=1 id) |
        // text entry (id=2: type2 notnull=1025 dirty=1025 id string "Yo")
        assert_eq!(
            out[0].1,
            fixture(
                "01 00 00 00 02 00 00 00 \
                 01 00 00 00 00 01 00 00 00 00 00 00 00 01 00 00 00 00 00 00 00 01 00 00 00 \
                 02 00 00 00 02 01 04 00 00 00 00 00 00 01 04 00 00 00 00 00 00 02 00 00 00 03 00 59 6f"
            )
        );
        // Dirty state consumed by the flush.
        assert!(registry.flush_updates(canvas_id).is_empty());
    }

    #[test]
    fn ack_only_own_canvas_and_only_own_observer() {
        let mut registry = CanvasRegistry::default();
        let first = registry.create_canvas();
        let second = registry.create_canvas();
        registry.spawn_to(first, 7).unwrap();
        registry.spawn_to(second, 7).unwrap();
        registry.spawn_to(first, 8).unwrap();

        // Foreign connection (9) and unknown canvas: no state change.
        assert!(!registry.ack(9, first));
        assert!(!registry.ack(7, 999));
        assert_eq!(
            registry.observer_status(first, 7),
            Some(ObserverStatus::Constructing)
        );

        // Own ack transitions only that canvas for that connection.
        assert!(registry.ack(7, first));
        assert_eq!(
            registry.observer_status(first, 7),
            Some(ObserverStatus::Constructed)
        );
        assert_eq!(
            registry.observer_status(second, 7),
            Some(ObserverStatus::Constructing)
        );
        assert_eq!(
            registry.observer_status(first, 8),
            Some(ObserverStatus::Constructing)
        );
    }

    #[test]
    fn styled_canvas_construct_bytes() {
        let mut registry = CanvasRegistry::default();
        let canvas_id = registry.create_canvas();
        let root = registry.element_mut(canvas_id, canvas_id).unwrap();
        root.set_background_color(StyleColor::value([1.0, 0.0, 0.0, 1.0]));
        root.set_display_opacity(StyleFloat::value(0.5));
        let payload = registry.spawn_to(canvas_id, 7).unwrap();
        // type0 notnull=13 children=0 id=1 |
        // Background: dirty=1 color(kw0 + 1,0,0,1) nullable=0 |
        // Display: dirty=1 opacity(kw0 + 0.5) + 3 Null keywords (initial writes
        // all direct fields) nullable=0 | visibility=1
        assert_eq!(
            payload,
            fixture(
                "00 0d 00 00 00 00 00 00 00 00 00 00 00 01 00 00 00 01 00 00 00 00 00 00 00 00 00 00 80 3f 00 00 00 00 00 00 00 00 00 00 80 3f 00 00 00 00 00 00 00 00 01 00 00 00 00 00 00 00 00 00 00 00 3f 01 01 01 00 00 00 00 00 00 00 00 01"
            )
        );
    }

    #[test]
    fn size_group_dedup_bytes() {
        let mut element = Element::new(ElementKind::Plain);
        element.set_id(Some(1));
        let size = StyleLength::value(Length {
            value: 100.0,
            unit: 1,
        });
        element.set_size_width(size);
        element.set_size_height(size);
        let mut w = NetworkWriter::new();
        write_element(&mut w, &element, true);
        // type1 notnull=65 children=0 id=1 | Size: dirty=3, one distinct value
        // (kw0 + 100.0 + unit1) mask=0b11, nullable=60 (min/max unset on initial)
        assert_eq!(
            w.into_bytes(),
            fixture(
                "01 41 00 00 00 00 00 00 00 00 00 00 00 01 00 00 00 \
                 03 00 00 00 00 00 00 00 01 00 00 00 c8 42 01 03 \
                 3c 00 00 00 00 00 00 00"
            )
        );
    }

    #[test]
    fn text_group_initial_bytes() {
        let mut element = Element::new(ElementKind::Text { content: None });
        element.set_id(Some(2));
        element.set_text_font(3);
        element.set_text_font_size(StyleLength::null());
        let mut w = NetworkWriter::new();
        write_element(&mut w, &element, true);
        // type2 notnull=513 children=0 id=2 | Text: dirty=33, font=3, four Null
        // enum keywords, length group count=0, color group count=0, shadow
        // keyword Null, nullable=3552 (all unset grouped fields on initial)
        assert_eq!(
            w.into_bytes(),
            fixture(
                "02 01 02 00 00 00 00 00 00 00 00 00 00 02 00 00 00 \
                 21 00 00 00 00 00 00 00 03 01 01 01 01 00 00 01 \
                 e0 0d 00 00 00 00 00 00"
            )
        );
    }

    #[test]
    fn visibility_and_destroy_gating() {
        let mut registry = CanvasRegistry::default();
        let canvas_id = registry.create_canvas();
        registry.spawn_to(canvas_id, 7).unwrap();
        registry.spawn_to(canvas_id, 8).unwrap();
        assert!(registry.ack(7, canvas_id));

        // Global visibility: only the Constructed observer.
        let out = registry.set_visibility(canvas_id, false, None);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, 7);
        assert_eq!(out[0].1, [1, 0, 0, 0, 0]);

        // Per-connection to a Constructing observer: refused (native returns false).
        assert!(registry.set_visibility(canvas_id, true, Some(8)).is_empty());
        assert_eq!(registry.set_visibility(canvas_id, true, Some(7)).len(), 1);

        // Disconnect forgets observers (native OnPlayerDisconnected).
        registry.forget_connection(8);
        assert_eq!(registry.observer_status(canvas_id, 8), None);

        // Destroy informs remaining observers and unregisters the canvas.
        let out = registry.destroy(canvas_id);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].1, fixture("01 00 00 00"));
        assert!(registry.canvas(canvas_id).is_none());
        assert!(!registry.ack(7, canvas_id));
    }

    #[test]
    fn recyclable_id_generator_matches_native() {
        let mut idgen = RecyclableIdGenerator::default();
        assert_eq!(idgen.generate(true, -1), 1);
        assert_eq!(idgen.generate(true, -1), 2);
        // ignoreId is skipped by looping (per-canvas child ids vs root id).
        let mut idgen = RecyclableIdGenerator::default();
        assert_eq!(idgen.generate(true, 1), 2);
        // Released ids are reused only once the free queue reaches 16.
        let mut idgen = RecyclableIdGenerator::default();
        for expected in 1..=16 {
            assert_eq!(idgen.generate(true, -1), expected);
        }
        for id in 1..=16 {
            idgen.release(id);
        }
        assert_eq!(idgen.generate(true, -1), 1);
        idgen.release(0);
        idgen.release(-3);
        assert_eq!(idgen.free.len(), 15);
        idgen.reset();
        assert_eq!(idgen.generate(true, -1), 1);
    }

    /// Integrated lifecycle not covered by the byte/gating tests above: two
    /// observers on one canvas, only the ACKed one receives visibility and
    /// updates; disconnect removes observers mid-life; dirty state survives a
    /// period with no observers (native `CheckChanges` requires a non-empty
    /// observer set); destroy + recreate starts clean and rejects stale ACKs.
    #[test]
    fn lifecycle_two_observers_ack_visibility_update_disconnect_recreate() {
        let mut registry = CanvasRegistry::default();
        let canvas_id = registry.create_canvas();
        let (text_id, _) = registry.add_text(canvas_id, canvas_id, "Hi").unwrap();

        // Both connections are issued the canvas as Constructing.
        let issued = registry.spawn_all(canvas_id, &[7, 8]);
        assert_eq!(issued.len(), 2);
        assert_eq!(
            registry.observer_status(canvas_id, 7),
            Some(ObserverStatus::Constructing)
        );
        assert_eq!(
            registry.observer_status(canvas_id, 8),
            Some(ObserverStatus::Constructing)
        );

        registry
            .element_mut(canvas_id, text_id)
            .unwrap()
            .set_content(Some("Yo".to_string()));

        // An unregistered connection cannot ACK; only conn 7's ACK counts.
        assert!(!registry.ack(9, canvas_id));
        assert!(registry.ack(7, canvas_id));
        assert_eq!(
            registry.observer_status(canvas_id, 8),
            Some(ObserverStatus::Constructing)
        );

        // Visibility after ACK: global fan-out reaches only conn 7;
        // per-connection visibility to the still-Constructing conn 8 is refused.
        let out = registry.set_visibility(canvas_id, true, None);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, 7);
        assert!(registry.set_visibility(canvas_id, true, Some(8)).is_empty());

        // Update after ACK: only conn 7. Header is canvas id + change count 2
        // (root id bit + text content; creation-time dirty survives construct,
        // as in the native flush).
        let out = registry.flush_updates(canvas_id);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, 7);
        assert_eq!(
            i32::from_le_bytes(out[0].1[0..4].try_into().unwrap()),
            canvas_id
        );
        assert_eq!(i32::from_le_bytes(out[0].1[4..8].try_into().unwrap()), 2);

        // Disconnect of the ACKed observer: gone, further ACKs rejected, and
        // with only a Constructing observer left nothing is sent.
        registry.forget_connection(7);
        assert_eq!(registry.observer_status(canvas_id, 7), None);
        assert!(!registry.ack(7, canvas_id));
        assert!(registry.set_visibility(canvas_id, false, None).is_empty());

        // No observers at all: flush sends nothing and keeps dirty state
        // (native `CheckChanges` gate `Root.Observers.Count != 0`).
        registry.forget_connection(8);
        registry
            .element_mut(canvas_id, text_id)
            .unwrap()
            .set_content(Some("Later".to_string()));
        assert!(registry.flush_updates(canvas_id).is_empty());

        // Re-issuing to conn 8 and ACKing flushes the preserved change.
        assert!(registry.spawn_to(canvas_id, 8).is_some());
        assert!(registry.ack(8, canvas_id));
        let out = registry.flush_updates(canvas_id);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, 8);
        assert!(out[0].1.windows(5).any(|w| w == b"Later"));

        // Destroy notifies the remaining observer and unregisters the canvas.
        let out = registry.destroy(canvas_id);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, 8);
        assert!(registry.canvas(canvas_id).is_none());

        // Recreate: fresh canvas (released id 1 waits in the free queue; below
        // the 16 threshold the auto-increment wins), no observers, and a stale
        // ACK from the previous incarnation is rejected until re-issued.
        let recreated_id = registry.create_canvas();
        assert_eq!(recreated_id, 2);
        assert!(registry.canvas(recreated_id).unwrap().observers.is_empty());
        assert!(!registry.ack(8, recreated_id));
        assert!(registry.spawn_to(recreated_id, 8).is_some());
        assert!(registry.ack(8, recreated_id));
    }
}
