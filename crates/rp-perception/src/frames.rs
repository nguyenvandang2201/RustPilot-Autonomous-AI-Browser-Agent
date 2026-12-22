//! Frames: which frame a viewport point falls in, and the point in that frame's coordinates.
//!
//! Coordinate actions are given in the top page's viewport. To find the element under a
//! point inside an iframe (for the policy check and for hit tests), the point is moved into
//! the frame's own coordinates, frame by frame.

use crate::raw::Rect;

/// An iframe's content box.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct FrameBox {
    pub frame_id: String,
    pub parent_id: Option<String>,
    /// Content box (inside borders and padding), in the top page's coordinates. The functions
    /// here work in any coordinate space, as long as points and boxes use the same one.
    pub rect: Rect,
    /// The frame's address (its `src` for a frame that cannot be read).
    #[serde(default)]
    pub url: String,
    /// Whether the frame's content is in the snapshot. Frames from other sites run in their own
    /// process and are only seen in screenshots.
    #[serde(default)]
    pub readable: bool,
}

fn contains(r: &Rect, x: f64, y: f64) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

fn depth(frames: &[FrameBox], f: &FrameBox) -> usize {
    let mut d = 0;
    let mut cur = f.parent_id.as_deref();
    while let Some(p) = cur {
        d += 1;
        if d > frames.len() {
            break;
        }
        cur = frames
            .iter()
            .find(|x| x.frame_id == p)
            .and_then(|x| x.parent_id.as_deref());
    }
    d
}

/// The innermost frame containing the point, or `None` for the top page.
///
/// A nested frame only counts when the point is also inside all of its ancestors, since a
/// parent frame clips what its children show.
#[must_use]
pub fn frame_at(frames: &[FrameBox], x: f64, y: f64) -> Option<&FrameBox> {
    frames
        .iter()
        .filter(|f| contains(&f.rect, x, y))
        .filter(|f| {
            let mut cur = f.parent_id.as_deref();
            let mut guard = 0;
            while let Some(p) = cur {
                guard += 1;
                let Some(parent) = frames.iter().find(|x| x.frame_id == p) else {
                    // The parent is the top page.
                    return true;
                };
                if !contains(&parent.rect, x, y) || guard > frames.len() {
                    return false;
                }
                cur = parent.parent_id.as_deref();
            }
            true
        })
        .max_by_key(|f| depth(frames, f))
}

/// The point in the coordinates of `frame`'s own viewport.
#[must_use]
pub fn to_frame(frame: &FrameBox, x: f64, y: f64) -> (f64, f64) {
    (x - frame.rect.x, y - frame.rect.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fb(id: &str, parent: Option<&str>, x: f64, y: f64, w: f64, h: f64) -> FrameBox {
        FrameBox {
            frame_id: id.into(),
            parent_id: parent.map(str::to_owned),
            rect: Rect {
                x,
                y,
                width: w,
                height: h,
            },
            ..FrameBox::default()
        }
    }

    #[test]
    fn picks_the_innermost_frame_under_a_point() {
        let frames = vec![
            fb("outer", Some("top"), 100.0, 100.0, 400.0, 300.0),
            fb("inner", Some("outer"), 150.0, 150.0, 100.0, 100.0),
            fb("side", Some("top"), 600.0, 0.0, 200.0, 200.0),
        ];
        assert_eq!(frame_at(&frames, 10.0, 10.0), None);
        assert_eq!(frame_at(&frames, 120.0, 120.0).unwrap().frame_id, "outer");
        assert_eq!(frame_at(&frames, 160.0, 160.0).unwrap().frame_id, "inner");
        assert_eq!(frame_at(&frames, 700.0, 50.0).unwrap().frame_id, "side");
        let inner = frame_at(&frames, 160.0, 170.0).unwrap();
        assert_eq!(to_frame(inner, 160.0, 170.0), (10.0, 20.0));
    }

    #[test]
    fn a_child_outside_its_parent_is_clipped() {
        // The child box sticks out of its parent; points outside the parent miss it.
        let frames = vec![
            fb("parent", None, 0.0, 0.0, 100.0, 100.0),
            fb("child", Some("parent"), 50.0, 50.0, 200.0, 200.0),
        ];
        assert_eq!(frame_at(&frames, 75.0, 75.0).unwrap().frame_id, "child");
        assert_eq!(frame_at(&frames, 150.0, 150.0), None);
        // Edges: the right and bottom edges belong to the outside.
        assert_eq!(frame_at(&frames, 100.0, 10.0), None);
    }
}
