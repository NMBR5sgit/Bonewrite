//! Orbit camera (Y-up canonical space) with projection and picking helpers.

use glam::{Mat4, Vec2, Vec3, Vec4Swizzles};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrbitCamera {
    pub target: Vec3,
    pub distance: f32,
    /// Radians about +Y; 0 looks down -Z.
    pub yaw: f32,
    /// Radians, positive looks down onto the target.
    pub pitch: f32,
    pub fov_y: f32,
}

impl Default for OrbitCamera {
    fn default() -> Self {
        Self { target: Vec3::ZERO, distance: 4.0, yaw: 0.6, pitch: 0.35, fov_y: 45f32.to_radians() }
    }
}

const PITCH_LIMIT: f32 = 1.5533; // 89°
const MIN_DISTANCE: f32 = 1e-4;

impl OrbitCamera {
    pub fn eye(&self) -> Vec3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        self.target + Vec3::new(sy * cp, sp, cy * cp) * self.distance
    }

    pub fn view(&self) -> Mat4 {
        glam::camera::rh::view::look_at_mat4(self.eye(), self.target, Vec3::Y)
    }

    /// Near/far planes follow the distance, so that both tiny and huge
    /// assets keep depth precision. wgpu clip space: NDC z in [0, 1], y up.
    pub fn proj(&self, aspect: f32) -> Mat4 {
        let near = (self.distance * 1e-3).max(1e-5);
        let far = (self.distance * 1e3).max(near * 10.0);
        glam::camera::rh::proj::directx::perspective(self.fov_y, aspect.max(1e-3), near, far)
    }

    pub fn view_proj(&self, aspect: f32) -> Mat4 {
        self.proj(aspect) * self.view()
    }

    /// Rotate by a mouse delta in pixels.
    pub fn orbit(&mut self, delta: Vec2) {
        self.yaw -= delta.x * 0.01;
        self.pitch = (self.pitch + delta.y * 0.01).clamp(-PITCH_LIMIT, PITCH_LIMIT);
    }

    /// Move the target in the view plane so the point under the cursor
    /// follows it; `viewport_height` is in the same pixels as `delta`.
    pub fn pan(&mut self, delta: Vec2, viewport_height: f32) {
        let world_per_px = 2.0 * self.distance * (self.fov_y * 0.5).tan() / viewport_height.max(1.0);
        let view = self.view();
        let right = view.row(0).xyz();
        let up = view.row(1).xyz();
        self.target += (-right * delta.x + up * delta.y) * world_per_px;
    }

    /// Zoom by wheel steps; positive moves closer.
    pub fn zoom(&mut self, steps: f32) {
        self.distance = (self.distance * 0.9f32.powf(steps)).max(MIN_DISTANCE);
    }

    /// Fit an axis-aligned box in view, keeping the current orientation.
    pub fn frame(&mut self, min: Vec3, max: Vec3) {
        if !(min.is_finite() && max.is_finite()) || min.cmpgt(max).any() {
            return;
        }
        self.target = (min + max) * 0.5;
        let radius = ((max - min).length() * 0.5).max(1e-3);
        self.distance = radius / (self.fov_y * 0.5).sin() * 1.1;
    }

    /// World point → pixel position (origin top-left) and NDC depth. `None`
    /// when the point is behind the camera.
    pub fn project(&self, p: Vec3, size: Vec2) -> Option<(Vec2, f32)> {
        let c = self.view_proj(size.x / size.y.max(1.0)) * p.extend(1.0);
        if c.w <= 1e-9 {
            return None;
        }
        let n = c.xyz() / c.w;
        Some((Vec2::new((n.x * 0.5 + 0.5) * size.x, (0.5 - n.y * 0.5) * size.y), n.z))
    }

    /// Ray through a pixel: (origin, unit direction).
    pub fn ray(&self, px: Vec2, size: Vec2) -> (Vec3, Vec3) {
        let inv = self.view_proj(size.x / size.y.max(1.0)).inverse();
        let ndc = Vec2::new(px.x / size.x.max(1.0) * 2.0 - 1.0, 1.0 - px.y / size.y.max(1.0) * 2.0);
        let a = inv.project_point3(ndc.extend(0.0));
        let b = inv.project_point3(ndc.extend(1.0));
        (a, (b - a).normalize_or_zero())
    }
}

/// Distance in pixels from `p` to the segment `a`-`b`.
pub fn point_segment_distance(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let t = if ab.length_squared() > 0.0 { ((p - a).dot(ab) / ab.length_squared()).clamp(0.0, 1.0) } else { 0.0 };
    (a + ab * t).distance(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: Vec2, b: Vec2) -> bool {
        a.distance(b) < 1e-2
    }

    #[test]
    fn target_projects_to_the_centre() {
        let c = OrbitCamera::default();
        let (px, depth) = c.project(c.target, Vec2::new(800.0, 600.0)).unwrap();
        assert!(near(px, Vec2::new(400.0, 300.0)), "{px}");
        assert!((0.0..1.0).contains(&depth));
        assert!(c.project(c.eye() + (c.eye() - c.target), Vec2::new(800.0, 600.0)).is_none(), "behind the camera");
    }

    #[test]
    fn ray_and_project_agree() {
        let c = OrbitCamera { target: Vec3::new(1.0, 2.0, 3.0), distance: 7.0, yaw: -0.4, pitch: 0.8, ..Default::default() };
        let size = Vec2::new(640.0, 480.0);
        let px = Vec2::new(100.0, 400.0);
        let (o, d) = c.ray(px, size);
        assert!((d.length() - 1.0).abs() < 1e-4);
        let (back, _) = c.project(o + d * 5.0, size).unwrap();
        // f32 through an inverted 1:10⁶ near/far projection: sub-pixel is the bar.
        assert!(back.distance(px) < 0.1, "{back}");
    }

    #[test]
    fn orbit_clamps_pitch_and_zoom_stays_positive() {
        let mut c = OrbitCamera::default();
        c.orbit(Vec2::new(0.0, 1e6));
        assert!(c.pitch <= PITCH_LIMIT);
        assert!(c.eye().is_finite());
        c.zoom(1e4);
        assert!(c.distance >= MIN_DISTANCE);
        c.zoom(-3.0);
        assert!(c.distance > MIN_DISTANCE);
    }

    #[test]
    fn pan_keeps_the_grabbed_point_under_the_cursor() {
        let mut c = OrbitCamera::default();
        let size = Vec2::new(800.0, 600.0);
        let p = c.target;
        let before = c.project(p, size).unwrap().0;
        c.pan(Vec2::new(40.0, -25.0), size.y);
        let after = c.project(p, size).unwrap().0;
        assert!(near(after - before, Vec2::new(40.0, -25.0)), "{}", after - before);
    }

    #[test]
    fn frame_fits_the_box() {
        let mut c = OrbitCamera::default();
        c.frame(Vec3::new(-1.0, 0.0, -1.0), Vec3::new(1.0, 2.0, 1.0));
        assert_eq!(c.target, Vec3::new(0.0, 1.0, 0.0));
        let size = Vec2::new(500.0, 500.0);
        for corner in [Vec3::new(-1.0, 0.0, -1.0), Vec3::new(1.0, 2.0, 1.0), Vec3::new(1.0, 0.0, -1.0)] {
            let (px, _) = c.project(corner, size).unwrap();
            assert!(px.cmpge(Vec2::ZERO).all() && px.cmple(size).all(), "{corner} → {px}");
        }
        let before = c;
        c.frame(Vec3::ONE, Vec3::ZERO);
        c.frame(Vec3::splat(f32::NAN), Vec3::ONE);
        assert_eq!(c, before, "invalid boxes are ignored");
    }

    #[test]
    fn segment_distance() {
        let (a, b) = (Vec2::ZERO, Vec2::new(10.0, 0.0));
        assert_eq!(point_segment_distance(Vec2::new(5.0, 3.0), a, b), 3.0);
        assert_eq!(point_segment_distance(Vec2::new(-4.0, 3.0), a, b), 5.0);
        assert_eq!(point_segment_distance(Vec2::new(1.0, 1.0), a, a), 2f32.sqrt());
    }
}
