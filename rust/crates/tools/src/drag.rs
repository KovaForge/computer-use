//! `drag`: press the left button at the start, move through one or more
//! waypoints without lifting, and release at the end.

use ports::{Action, BoxFuture, Point, Screen};
use serde_json::{Map, Value, json};

use crate::args::{self, invalid};
use crate::registry::{CallError, Tool, ToolOutput, ToolSpec};

pub struct Drag;

/// Maximum waypoints in one continuous `points` stroke.
const MAX_POINTS: usize = 200;

/// Parses either `points` (`[[x, y], ...]` or `[{"x": x, "y": y}, ...]`) or
/// `x1`, `y1`, `x2`, `y2` into at least two points.
pub(crate) fn parse_points(args: &Map<String, Value>) -> Result<Vec<Point>, CallError> {
    if let Some(points) = args.get("points").filter(|v| !v.is_null()) {
        if ["x1", "y1", "x2", "y2"]
            .iter()
            .any(|k| args.get(*k).is_some_and(|v| !v.is_null()))
        {
            return Err(invalid(
                "pass either `points` or `x1`/`y1`/`x2`/`y2`, not both",
            ));
        }
        let items = points.as_array().ok_or_else(|| {
            invalid(format!(
                "`points` must be a list of 2 to {MAX_POINTS} points, not {points}"
            ))
        })?;
        if items.len() < 2 || items.len() > MAX_POINTS {
            return Err(invalid(format!(
                "`points` must have 2 to {MAX_POINTS} points, not {}",
                items.len()
            )));
        }
        return items
            .iter()
            .enumerate()
            .map(|(i, item)| parse_waypoint(item, i))
            .collect();
    }
    let has_endpoints = ["x1", "y1", "x2", "y2"]
        .iter()
        .any(|k| args.get(*k).is_some_and(|v| !v.is_null()));
    if !has_endpoints {
        return Err(invalid("pass `x1`/`y1`/`x2`/`y2` or `points` to drag"));
    }
    let from = args::point(args, "x1", "y1")?;
    let to = args::point(args, "x2", "y2")?;
    Ok(vec![from, to])
}

fn parse_waypoint(value: &Value, index: usize) -> Result<Point, CallError> {
    let coord = |v: &Value, axis: &str| {
        v.as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| {
                invalid(format!(
                    "`points[{index}].{axis}` must be a whole number of pixels, 0 or more, not {v}"
                ))
            })
    };
    match value {
        Value::Array(pair) if pair.len() == 2 => Ok(Point {
            x: coord(&pair[0], "x")?,
            y: coord(&pair[1], "y")?,
        }),
        Value::Object(obj) => args::point(obj, "x", "y").map_err(|e| match e {
            CallError::InvalidArguments(why) => invalid(format!("`points[{index}]`: {why}")),
            other => other,
        }),
        other => Err(invalid(format!(
            "`points[{index}]` must be [x, y] or {{\"x\": x, \"y\": y}}, not {other}"
        ))),
    }
}

impl Tool for Drag {
    fn name(&self) -> &'static str {
        "drag"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "x1": {"type": "integer", "description": "Where to press: pixels from the left."},
                "y1": {"type": "integer", "description": "Where to press: pixels from the top."},
                "x2": {"type": "integer", "description": "Where to release: pixels from the left."},
                "y2": {"type": "integer", "description": "Where to release: pixels from the top."},
                "points": {
                    "type": "array",
                    "minItems": 2,
                    "maxItems": MAX_POINTS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "x": {"type": "integer", "description": "Pixels from the left."},
                            "y": {"type": "integer", "description": "Pixels from the top."}
                        },
                        "required": ["x", "y"]
                    },
                    "description": "Waypoints for one continuous multi-point stroke without lifting \
                                    the button, each {\"x\": x, \"y\": y} or [x, y] (2 to 200 points). \
                                    Use instead of x1/y1/x2/y2 for curves and drawing.",
                },
                "release": {
                    "type": "boolean",
                    "default": true,
                    "description": "Release the left button at the end. Pass false to leave it \
                                    held for mid-drag screenshots, Escape, or a later `mouse_up`. \
                                    Default true.",
                },
                "screenshot": args::screenshot_schema(),
            },
        });
        ToolSpec::new(
            "drag",
            format!(
                "Press the left button at (x1, y1), move to (x2, y2), and release — or pass `points` \
                 for a continuous multi-point stroke without lifting (drawing, curves, sliders, or drag). {}",
                args::INPUT_HINT
            ),
            schema,
        )
    }

    fn takes_screenshot(&self) -> bool {
        true
    }

    fn call<'a>(
        &'a self,
        screen: &'a dyn Screen,
        args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            let points = parse_points(&args)?;
            let release = args::flag_or(&args, "release", true)?;
            let count = points.len();
            let (Some(&from), Some(&to)) = (points.first(), points.last()) else {
                return Err(invalid("`points` must have at least 2 points"));
            };
            let action = if release {
                Action::Drag(points)
            } else {
                Action::DragHold(points)
            };
            let held = if release { "" } else { " (left button held)" };
            Ok(match screen.act(action).await {
                Ok(()) if count == 2 => ToolOutput::text(format!(
                    "Dragged from ({}, {}) to ({}, {}){held}.",
                    from.x, from.y, to.x, to.y
                )),
                Ok(()) => ToolOutput::text(format!(
                    "Dragged through {count} points from ({}, {}) to ({}, {}){held}.",
                    from.x, from.y, to.x, to.y
                )),
                Err(e) => ToolOutput::error(format!("Couldn't drag: {e}")),
            })
        })
    }
}
