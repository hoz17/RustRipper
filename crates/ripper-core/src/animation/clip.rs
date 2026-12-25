//! Creates the curves of an animation clip from the numbers which the game contains.

use std::collections::BTreeSet;
use std::sync::Arc;

use ripper_io::types::TypeNode;
use ripper_io::{UnityVersion, Value};

use super::muscles::muscle_name;
use super::names::{Names, name_with_checksum};
use crate::class;
use crate::convert::{convert, set};
use crate::game::{AssetId, Game};

/// A point of a curve. Until the next one, the curve is a polynomial of the time since this point.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Point {
    time: f32,
    value: f32,
    /// The factors of the third, second and first power.
    factors: [f32; 3],
    in_slope: f32,
    out_slope: f32,
}

impl Point {
    /// The value and the slope of the curve after this point.
    fn at(&self, time: f32) -> (f32, f32) {
        let [a, b, c] = self.factors.map(f64::from);
        let t = f64::from(time) - f64::from(self.time);
        let value = ((a * t + b) * t + c) * t + f64::from(self.value);
        (value as f32, ((3.0 * a * t + 2.0 * b) * t + c) as f32)
    }
}

type Curve = Vec<Point>;

/// What a curve changes.
struct Binding<'a> {
    value: &'a Value,
    class_id: i32,
    attribute: u32,
    kind: i64,
}

impl<'a> Binding<'a> {
    fn new(value: &'a Value) -> Self {
        let class = value.get("typeID").or_else(|| value.get("classID")).and_then(Value::as_i64);
        Self { value, class_id: class.unwrap_or(0) as i32, attribute: value.int("attribute") as u32, kind: value.int("customType") }
    }

    /// The list with the curves for the position, rotation or size of an object, and the number of values.
    fn transform(&self) -> Option<(&'static str, usize)> {
        if !matches!(self.class_id, class::TRANSFORM | class::RECT_TRANSFORM) {
            return None;
        }
        match self.attribute {
            1 => Some(("m_PositionCurves", 3)),
            2 => Some(("m_RotationCurves", 4)),
            3 => Some(("m_ScaleCurves", 3)),
            4 => Some(("m_EulerCurves", 3)),
            _ => None,
        }
    }

    /// Whether the values are numbers in the list of assets.
    fn is_reference(&self) -> bool {
        self.value.int("isPPtrCurve") != 0
    }
}

/// Fills the curves and settings which clips only have in the editor.
pub fn fill_clip(game: &Game, names: &Names, id: AssetId, original: &Value, result: &mut Value) {
    let muscles = original.at("m_MuscleClip");
    if let (Some(Value::Object(node, settings)), Value::Object(..)) = (result.get_mut("m_AnimationClipSettings"), muscles) {
        for (field, setting) in node.children.iter().zip(settings) {
            if let Some(value) = muscles.get(&field.name) {
                *setting = convert(value, field);
            }
        }
    }
    let bindings: Vec<Binding> = original.at("m_ClipBindingConstant.genericBindings").items().iter().map(Binding::new).collect();
    let has_curves = ["m_PositionCurves", "m_RotationCurves", "m_ScaleCurves", "m_EulerCurves", "m_FloatCurves", "m_PPtrCurves"]
        .iter()
        .any(|list| !original.at(list).items().is_empty());
    if bindings.is_empty() || has_curves {
        return;
    }
    let data = muscles.path("m_Clip.data").unwrap_or(muscles.at("m_Clip"));
    let version = game.version_of(id);
    let curves = read_curves(data, original, &bindings, version);
    let mut next = 0;
    for binding in &bindings {
        let count = binding.transform().map_or(1, |(_, count)| count);
        let own = curves.get(next..next + count);
        next += count;
        let Some(own) = own.filter(|own| own.iter().any(|curve| !curve.is_empty())) else {
            continue;
        };
        let path = names.path(game, binding.value.int("path") as u32);
        if let Some((list, _)) = binding.transform() {
            add_curve(result, list, |curve| {
                set(curve, "path", &*path);
                if list == "m_EulerCurves" {
                    set(curve, "curve.m_RotationOrder", binding.kind);
                }
                points_of(curve, "curve.m_Curve", |node| join(own).iter().map(|(time, parts)| vector_key(node, *time, parts)).collect());
            });
            continue;
        }
        let script = game.resolve(id.file, binding.value.pointer("script"));
        let (attribute, class_id) = attribute_name(game, names, binding, script, version);
        let path = if binding.kind == ANIMATOR_MUSCLE { "".into() } else { path };
        let list = if binding.is_reference() { "m_PPtrCurves" } else { "m_FloatCurves" };
        let assets = original.at("m_ClipBindingConstant.pptrCurveMapping").items();
        add_curve(result, list, |curve| {
            set(curve, "path", &*path);
            set(curve, "attribute", &*attribute);
            set(curve, "classID", class_id);
            set(curve, "script", binding.value.pointer("script"));
            if binding.is_reference() {
                // The editor marks curves of references with this number.
                set(curve, "flags", 2);
                points_of(curve, "curve", |node| own[0].iter().map(|point| reference_key(node, point, assets)).collect());
            } else {
                points_of(curve, "curve.m_Curve", |node| own[0].iter().map(|point| number_key(node, point, version)).collect());
            }
        });
    }
}

const ANIMATOR_MUSCLE: i64 = 8;

/// All curves of a clip in the order of the bindings.
fn read_curves(data: &Value, clip: &Value, bindings: &[Binding], version: UnityVersion) -> Vec<Curve> {
    let is_reference: Vec<bool> =
        bindings.iter().flat_map(|b| std::iter::repeat_n(b.is_reference(), b.transform().map_or(1, |(_, count)| count))).collect();
    let streamed = data.at("m_StreamedClip");
    let count = (streamed.int("curveCount") + streamed.int("discreteCurveCount")).clamp(0, is_reference.len() as i64) as usize;
    let numbers: Vec<u32> = streamed.at("data").items().iter().map(|n| n.as_i64().unwrap_or(0) as u32).collect();
    let (mut curves, last_time) = read_streamed(&numbers, count, &is_reference);
    // Before Unity 2021, a curve could not jump at a point to the value of the next one.
    let can_jump = version.at_least(2021, 1);
    for (curve, _) in curves.iter_mut().zip(&is_reference).filter(|(_, is_reference)| !**is_reference) {
        find_slopes(curve, can_jump);
    }

    let dense = data.at("m_DenseClip");
    curves.extend(read_dense(dense));

    let stop_time = clip.at("m_MuscleClip").float("m_StopTime");
    let rate = clip.float("m_SampleRate");
    // References add an image to the length of the clip after the last change.
    let one_more = last_time.is_some_and(|(time, has_reference)| {
        has_reference && time > 0.0 && (stop_time * rate).round() as i64 - (time * rate).round() as i64 == 1
    });
    let end = if one_more { last_time.map_or(stop_time, |(time, _)| time) } else { stop_time };
    for number in data.at("m_ConstantClip.data").items() {
        let point = Point { value: number.as_f32().unwrap_or_default(), ..Point::default() };
        curves.push(if end > 0.0 { vec![point, Point { time: end, ..point }] } else { vec![point] });
    }
    curves
}

/// Reads curves which are stored as points with the polynomials after them. Also returns the time of the last point and whether a
/// reference changes there.
fn read_streamed(numbers: &[u32], count: usize, is_reference: &[bool]) -> (Vec<Curve>, Option<(f32, bool)>) {
    let mut curves = vec![Curve::new(); count];
    // The first entry is far before the start. It has the values which the curves have until their first points.
    let mut before: Vec<Option<Point>> = vec![None; count];
    let mut last = None;
    let mut rest = numbers;
    while let [time, points, tail @ ..] = rest {
        let time = f32::from_bits(*time);
        let points = (*points as usize).min(tail.len() / 5);
        rest = &tail[points * 5..];
        if points == 0 || !time.is_finite() {
            continue;
        }
        last = Some((time, false));
        for point in tail[..points * 5].chunks_exact(5) {
            let index = point[0] as usize;
            let [a, b, c, value] = [1, 2, 3, 4].map(|n| f32::from_bits(point[n]));
            let Some(curve) = curves.get_mut(index) else {
                continue;
            };
            let point = Point { time, value, factors: [a, b, c], ..Point::default() };
            if is_reference[index] {
                last = Some((time, true));
            }
            if time < -1e30 {
                before[index] = Some(Point { time: 0.0, ..point });
                continue;
            }
            // Only the last of several points at the same time counts.
            curve.pop_if(|last| last.time == time);
            curve.push(point);
        }
    }
    for (index, (curve, before)) in curves.iter_mut().zip(before).enumerate() {
        let Some(before) = before else {
            continue;
        };
        // References have no points before their first change, except for this one.
        if curve.is_empty() || is_reference[index] && curve[0].time > 0.0 {
            curve.insert(0, Point { factors: [0.0; 3], ..before });
        }
    }
    (curves, last)
}

/// Finds the slopes on both sides of the points from the polynomials between them.
///
/// Polynomials without a slope are special: they belong to flat parts, and to points where the curve jumps to another value. A curve
/// with an infinite slope after a point keeps its value until the next point. With a negative infinite slope it has the value of the
/// next point at once, so that the stored value is not that of the point.
fn find_slopes(curve: &mut [Point], can_jump: bool) {
    // The value at the next point according to the polynomial before it, and whether it was calculated and is not exact.
    let mut left = curve.first().map_or(0.0, |point| f64::from(point.value));
    let mut is_calculated = false;
    for index in 1..curve.len() {
        let [point, next] = &mut curve[index - 1..=index] else {
            continue;
        };
        let mut next_left = (f64::from(next.value), false);
        if point.factors != [0.0; 3] {
            point.out_slope = point.factors[2];
            next.in_slope = point.at(next.time).1;
            if can_jump && next.factors == [0.0; 3] {
                next_left = (f64::from(point.at(next.time).0), true);
            }
        } else {
            let value = f64::from(point.value);
            let difference = (value - left).abs() / left.abs().max(value.abs());
            let is_jump = can_jump && value != left && (!is_calculated || difference > 5e-7);
            if is_jump {
                point.out_slope = f32::NEG_INFINITY;
                if next.factors == [0.0; 3] {
                    next_left = (value, false);
                }
                point.value = left as f32;
            } else if point.value != next.value {
                point.out_slope = f32::INFINITY;
            }
        }
        (left, is_calculated) = next_left;
    }
}

/// Reads curves which have a value for each image of the clip. The game connects the values with straight lines.
fn read_dense(dense: &Value) -> Vec<Curve> {
    let count = dense.int("m_CurveCount").max(0) as usize;
    let samples: Vec<f32> = dense.at("m_SampleArray").items().iter().map(|n| n.as_f32().unwrap_or_default()).collect();
    let (rate, start) = (dense.float("m_SampleRate").max(1e-3), dense.float("m_BeginTime"));
    let line = |curve: usize| {
        let points = samples.chunks_exact(count).enumerate();
        let mut points: Curve =
            points.map(|(image, values)| Point { time: image as f32 / rate + start, value: values[curve], ..Point::default() }).collect();
        for index in 1..points.len() {
            let slope = (points[index].value - points[index - 1].value) / (points[index].time - points[index - 1].time);
            points[index - 1].factors[2] = slope;
            points[index - 1].out_slope = slope;
            points[index].in_slope = slope;
        }
        points
    };
    (0..if samples.is_empty() { 0 } else { count }).map(line).collect()
}

/// Puts the curves of the parts of a vector together. If a part has no point at a time where another one has, it is calculated.
fn join(curves: &[Curve]) -> Vec<(f32, Vec<Point>)> {
    let times: BTreeSet<Time> = curves.iter().flatten().map(|point| Time(point.time)).collect();
    let part = |curve: &Curve, time: f32| {
        let after = curve.partition_point(|point| point.time <= time);
        match curve.get(after.wrapping_sub(1)) {
            Some(point) if point.time == time => *point,
            Some(point) if after < curve.len() => {
                let (value, slope) = point.at(time);
                Point { time, value, in_slope: slope, out_slope: slope, factors: [0.0; 3] }
            }
            // Before the first and after the last point, the curve keeps its value.
            Some(point) => Point { time, value: point.value, ..Point::default() },
            None => Point { time, value: curve.first().map_or(0.0, |point| point.value), ..Point::default() },
        }
    };
    times.into_iter().map(|Time(time)| (time, curves.iter().map(|curve| part(curve, time)).collect())).collect()
}

/// A time which can be sorted.
#[derive(Clone, Copy)]
struct Time(f32);

impl Ord for Time {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl PartialOrd for Time {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Time {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Time {}

/// Adds a curve with the usual settings to a list of the clip.
fn add_curve(clip: &mut Value, list: &str, fill: impl FnOnce(&mut Value)) {
    let Some(Value::Array(node, items)) = clip.get_mut(list) else {
        return;
    };
    let Some(element) = node.element() else {
        return;
    };
    let mut curve = Value::default_of(element);
    for (field, number) in [("m_PreInfinity", 2), ("m_PostInfinity", 2), ("m_RotationOrder", 4)] {
        set(&mut curve, &format!("curve.{field}"), number);
    }
    fill(&mut curve);
    items.push(curve);
}

/// Replaces the points of a curve. They are created for the type which the list has in the version of the project.
fn points_of(curve: &mut Value, path: &str, create: impl FnOnce(&Arc<TypeNode>) -> Vec<Value>) {
    let Some(Value::Array(node, items)) = path.split('.').try_fold(curve, |value, name| value.get_mut(name)) else {
        return;
    };
    if let Some(element) = node.element() {
        *items = create(element);
    }
}

/// Creates a point from the values of its fields.
fn key(node: &Arc<TypeNode>, field: impl Fn(&TypeNode) -> Option<Value>) -> Value {
    Value::Object(node.clone(), node.children.iter().map(|child| field(child).unwrap_or_else(|| Value::default_of(child))).collect())
}

const WEIGHT: f32 = 1.0 / 3.0;

fn number_key(node: &Arc<TypeNode>, point: &Point, version: UnityVersion) -> Value {
    // The slopes on both sides do not depend on each other. The editor shows infinite ones as steps.
    let steps = point.out_slope.is_infinite() && version.at_least(5, 5);
    key(node, |field| {
        Some(match &*field.name {
            "time" => Value::Float(point.time),
            "value" => Value::Float(point.value),
            "inSlope" => Value::Float(point.in_slope),
            "outSlope" => Value::Float(point.out_slope),
            "tangentMode" => Value::Int(if steps { 97 } else { 1 }),
            "inWeight" | "outWeight" => Value::Float(WEIGHT),
            _ => return None,
        })
    })
}

fn vector_key(node: &Arc<TypeNode>, time: f32, parts: &[Point]) -> Value {
    let vector = |field: &TypeNode, part: &dyn Fn(&Point) -> f32| {
        let values = field.children.iter().enumerate().map(|(n, _)| Value::Float(parts.get(n).map_or(0.0, part)));
        Value::Object(Arc::new(field.clone()), values.collect())
    };
    key(node, |field| {
        Some(match &*field.name {
            "time" => Value::Float(time),
            "value" => vector(field, &|point| point.value),
            "inSlope" => vector(field, &|point| point.in_slope),
            "outSlope" => vector(field, &|point| point.out_slope),
            "inWeight" | "outWeight" => vector(field, &|_| WEIGHT),
            _ => return None,
        })
    })
}

fn reference_key(node: &Arc<TypeNode>, point: &Point, assets: &[Value]) -> Value {
    let asset = (point.value >= 0.0).then(|| assets.get(point.value as usize)).flatten();
    key(node, |field| match &*field.name {
        "time" => Some(Value::Float(point.time)),
        "value" => asset.map(|asset| convert(asset, &Arc::new(field.clone()))),
        _ => None,
    })
}

/// The name of the field which a curve changes, and the class with it.
fn attribute_name(game: &Game, names: &Names, binding: &Binding, script: Option<AssetId>, version: UnityVersion) -> (Arc<str>, i32) {
    let hash = binding.attribute;
    let engine_field = |class_id: i32| names.field(game, class_id, hash);
    let list = |name: &str| Some(format!("{name}.Array.data[{}]", hash >> 8));
    let known: Option<Arc<str>> = match binding.kind {
        ANIMATOR_MUSCLE => return (muscle_name(hash, version).unwrap_or_else(|| format!("Muscle {hash}")).into(), class::ANIMATOR),
        20 => {
            let shape = names.blend_shape(game, hash).unwrap_or_else(|| name_with_checksum("shape_", hash).into());
            Some(format!("blendShape.{shape}").into())
        }
        21 => Some(format!("m_Materials.Array.data[{hash}]").into()),
        22 => {
            let name = names.material_property(game, hash).unwrap_or_else(|| format!("property_0x{:X}", hash & 0x0FFF_FFFF).into());
            // The highest bits say which part of the property it is.
            let part = (hash >> 28 & 3) as usize;
            let letters = if hash & 0x4000_0000 != 0 { ["r", "g", "b", "a"] } else { ["x", "y", "z", "w"] };
            Some(if hash & 0x8000_0000 != 0 { format!("material.{name}") } else { format!("material.{name}.{}", letters[part]) }.into())
        }
        23 if hash == 0 => Some("m_Sprite".into()),
        31..=36 => constraint_field(binding.kind, hash, &list).map(Into::into),
        _ => None,
    };
    let find = || {
        if binding.class_id == class::MONO_BEHAVIOUR {
            return names.script_field(game, script, hash).or_else(|| engine_field(class::MONO_BEHAVIOUR));
        }
        engine_field(binding.class_id)
    };
    let prefix = if binding.class_id == class::MONO_BEHAVIOUR { "script_" } else { "field_" };
    (known.or_else(find).unwrap_or_else(|| name_with_checksum(prefix, hash).into()), binding.class_id)
}

/// The fields of the constraints, which are numbered.
fn constraint_field(kind: i64, hash: u32, list: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let number = (hash & 0xF) as usize;
    let source = |first: usize| match number.checked_sub(first) {
        Some(0) => list("m_Sources").map(|item| format!("{item}.sourceTransform")),
        Some(1) => list("m_Sources").map(|item| format!("{item}.weight")),
        _ => None,
    };
    let axis = |number: usize| ["x", "y", "z"][number % 3];
    let three = |rest: &str, offset: &str, affect: &str| match number {
        0..=2 => Some(format!("{rest}.{}", axis(number))),
        3 => Some("m_Weight".to_owned()),
        4..=6 => Some(format!("{offset}.{}", axis(number - 4))),
        7..=9 => Some(format!("{affect}{}", axis(number - 7).to_uppercase())),
        10 => Some("m_Active".to_owned()),
        _ => source(11),
    };
    match kind {
        31 => three("m_RestTranslation", "m_TranslationOffset", "m_AffectTranslation"),
        32 => three("m_RestRotation", "m_RotationOffset", "m_AffectRotation"),
        33 => three("m_ScaleAtRest", "m_ScalingOffset", "m_AffectScaling"),
        34 => match number {
            0 => Some("m_Weight".to_owned()),
            1..=3 => Some(format!("m_AffectRotation{}", axis(number - 1).to_uppercase())),
            4 => Some("m_Active".to_owned()),
            5 => Some("m_WorldUpObject".to_owned()),
            _ => source(6),
        },
        35 => match number {
            0 => Some("m_Weight".to_owned()),
            1..=3 => Some(format!("m_AffectTranslation{}", axis(number - 1).to_uppercase())),
            4..=6 => Some(format!("m_AffectRotation{}", axis(number - 4).to_uppercase())),
            7 => Some("m_Active".to_owned()),
            8..=10 => list("m_TranslationOffsets").map(|item| format!("{item}.{}", axis(number - 8))),
            11..=13 => list("m_RotationOffsets").map(|item| format!("{item}.{}", axis(number - 11))),
            _ => source(14),
        },
        36 => match number {
            0 => Some("m_Weight".to_owned()),
            1 => Some("m_Active".to_owned()),
            2 => Some("m_WorldUpObject".to_owned()),
            5 => Some("m_Roll".to_owned()),
            _ => source(3),
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(time: f32, value: f32, factors: [f32; 3]) -> Point {
        Point { time, value, factors, ..Point::default() }
    }

    #[test]
    fn slopes_follow_from_the_polynomials() {
        // From 0 to 1 with flat ends: 3t² - 2t³, and then a line down to 0.
        let mut curve = [point(0.0, 0.0, [-2.0, 3.0, 0.0]), point(1.0, 1.0, [0.0, 0.0, -0.5]), point(3.0, 0.0, [0.0; 3])];
        find_slopes(&mut curve, true);
        assert_eq!(curve.map(|p| (p.in_slope, p.out_slope)), [(0.0, 0.0), (0.0, -0.5), (-0.5, 0.0)]);
        assert_eq!(curve[0].at(0.5), (0.5, 1.5));
    }

    #[test]
    fn steps_have_infinite_slopes() {
        let mut curve = [point(0.0, 1.0, [0.0; 3]), point(1.0, 2.0, [0.0; 3]), point(2.0, 2.0, [0.0; 3])];
        find_slopes(&mut curve, true);
        assert_eq!(curve.map(|p| p.out_slope), [f32::INFINITY, 0.0, 0.0]);
        // A line up to 1 at 1 s, from where the value is that of the last point at once.
        let mut curve = [point(0.0, 0.0, [0.0, 0.0, 1.0]), point(1.0, 5.0, [0.0; 3]), point(2.0, 5.0, [0.0; 3])];
        find_slopes(&mut curve, true);
        assert_eq!((curve[1].value, curve[1].in_slope, curve[1].out_slope), (1.0, 1.0, f32::NEG_INFINITY));
    }

    #[test]
    fn parts_of_vectors_get_the_same_times() {
        let line = vec![point(0.0, 0.0, [0.0, 0.0, 2.0]), point(2.0, 4.0, [0.0; 3])];
        let joined = join(&[line, vec![point(1.0, 7.0, [0.0; 3])]]);
        let values: Vec<_> = joined.iter().map(|(time, parts)| (*time, parts[0].value, parts[1].value)).collect();
        assert_eq!(values, [(0.0, 0.0, 7.0), (1.0, 2.0, 7.0), (2.0, 4.0, 7.0)]);
    }
}
