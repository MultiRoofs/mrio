//! Solar geometry for roof sun-hours and clear-sky irradiance.
//!
//! This module is CRS-agnostic: callers supply the site latitude/longitude
//! (WGS84) and geometry in any projected CRS whose axes are (east, north, up)
//! — true for all commonly used European national grids and UTM zones. It
//! provides:
//!
//! 1. astronomy: sunrise/sunset and sun position per timestep (NREL SPA via
//!    the `solar-positioning` crate, refraction-corrected),
//! 2. clear-sky beam irradiance (Ineichen) for the direct component,
//! 3. geometry: triangle collection, BVH-accelerated shadow rays and roof
//!    surface sampling.

use bvh::aabb::{Aabb, Bounded};
use bvh::bounding_hierarchy::BHShape;
use bvh::bvh::Bvh;
use bvh::ray::Ray;
use nalgebra::{Point3, Vector3};
use solar_positioning::{
    time::JulianDate, Horizon, Location, RefractionCorrection, SolarEvents, SolarPositions,
};

/// ΔT (TT − UT1) in seconds. A constant is plenty accurate here: the resulting
/// sun-position error is orders of magnitude below the 20-min step size.
const DELTA_T_S: f64 = 69.0;

/// Timestep of the single-day sun-hours integration, in minutes.
pub const SUN_HOURS_TIMESTEP_MIN: u32 = 20;

/// Timestep of the annual irradiance integration, in minutes.
pub const IRRADIANCE_TIMESTEP_MIN: u32 = 60;

/// Surfaces larger than this area (m²) are grid-sampled instead of represented
/// by a single point.
pub const GRID_THRESHOLD_AREA_M2: f64 = 50.0;

/// Grid spacing (m) for large-surface sampling.
pub const GRID_SPACING_M: f64 = 2.0;

/// Upper bound on sample points generated for a single surface; the grid
/// spacing is widened when a surface would produce more.
pub const MAX_POINTS_PER_SURFACE: usize = 200;

/// Sample origins are offset along the surface normal by this amount so the
/// surface's own triangles (and its coplanar neighbours) never self-shadow.
const ORIGIN_OFFSET_M: f64 = 0.02;

/// Monthly Linke turbidity profiles for Europe (approximate SoDA/Meteonorm
/// climatology). Northern maritime air is clean; Mediterranean summer air is
/// aerosol-heavy (dust, haze).
const LINKE_NORTH: [f64; 12] = [2.9, 3.0, 3.1, 3.4, 3.8, 4.2, 4.5, 4.4, 3.8, 3.3, 3.0, 2.8];
const LINKE_SOUTH: [f64; 12] = [3.2, 3.1, 3.3, 3.6, 4.2, 4.9, 5.4, 5.3, 4.4, 3.7, 3.3, 3.1];

/// Linke turbidity for a European site, interpolated by latitude between the
/// northern profile (at/above 55°N) and the southern profile (at/below 40°N).
/// A ±0.5 turbidity error shifts DNI by only a few percent.
pub fn linke_turbidity(lat: f64, month: u32) -> f64 {
    let m = month.clamp(1, 12) as usize - 1;
    let t = ((55.0 - lat) / 15.0).clamp(0.0, 1.0);
    LINKE_NORTH[m] * (1.0 - t) + LINKE_SOUTH[m] * t
}

/// Days in month, leap-year aware.
pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Day of year (1-based).
pub fn day_of_year(year: i32, month: u32, day: u32) -> u32 {
    let mut doy = day;
    for m in 1..month {
        doy += days_in_month(year, m);
    }
    doy
}

/// Representative day (month, day) per month for annual irradiance
/// integration — Klein (1977) characteristic declination days. The sun's
/// declination barely moves mid-month, so weighting these 12 days by month
/// length approximates a daily integration to within a few percent.
pub const REPRESENTATIVE_DAYS: [(u32, u32); 12] = [
    (1, 17),
    (2, 16),
    (3, 16),
    (4, 15),
    (5, 15),
    (6, 11),
    (7, 17),
    (8, 16),
    (9, 15),
    (10, 15),
    (11, 14),
    (12, 10),
];

// ---------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------

/// A world-space triangle used both as occluder and as sampling domain.
#[derive(Debug, Clone, Copy)]
pub struct Tri {
    pub v: [[f64; 3]; 3],
    node_index: usize,
}

impl Tri {
    pub fn new(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> Self {
        Tri {
            v: [a, b, c],
            node_index: 0,
        }
    }

    pub fn area(&self) -> f64 {
        let e1 = sub(self.v[1], self.v[0]);
        let e2 = sub(self.v[2], self.v[0]);
        0.5 * cross(e1, e2).iter().map(|x| x * x).sum::<f64>().sqrt()
    }

    /// Unit normal (counter-clockwise winding; orientation only matters up to
    /// sign for shadowing, but sampling offsets use it).
    pub fn normal(&self) -> [f64; 3] {
        let e1 = sub(self.v[1], self.v[0]);
        let e2 = sub(self.v[2], self.v[0]);
        let n = cross(e1, e2);
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len < 1e-12 {
            [0.0, 0.0, 1.0]
        } else {
            [n[0] / len, n[1] / len, n[2] / len]
        }
    }

    pub fn centroid(&self) -> [f64; 3] {
        [
            (self.v[0][0] + self.v[1][0] + self.v[2][0]) / 3.0,
            (self.v[0][1] + self.v[1][1] + self.v[2][1]) / 3.0,
            (self.v[0][2] + self.v[1][2] + self.v[2][2]) / 3.0,
        ]
    }
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

impl Bounded<f64, 3> for Tri {
    fn aabb(&self) -> Aabb<f64, 3> {
        let mut min = self.v[0];
        let mut max = self.v[0];
        for p in &self.v[1..] {
            for k in 0..3 {
                min[k] = min[k].min(p[k]);
                max[k] = max[k].max(p[k]);
            }
        }
        Aabb::with_bounds(
            Point3::new(min[0], min[1], min[2]),
            Point3::new(max[0], max[1], max[2]),
        )
    }
}

impl BHShape<f64, 3> for Tri {
    fn set_bh_node_index(&mut self, index: usize) {
        self.node_index = index;
    }
    fn bh_node_index(&self) -> usize {
        self.node_index
    }
}

/// Möller–Trumbore ray-triangle test; `dir` must be normalized. Only accepts
/// hits strictly in front of the origin (beyond a small epsilon).
fn ray_hits_triangle(origin: [f64; 3], dir: [f64; 3], v: &[[f64; 3]; 3]) -> bool {
    let e1 = sub(v[1], v[0]);
    let e2 = sub(v[2], v[0]);
    let p = cross(dir, e2);
    let det = dot(e1, p);
    if det.abs() < 1e-12 {
        return false; // parallel
    }
    let inv_det = 1.0 / det;
    let t = sub(origin, v[0]);
    let u = dot(t, p) * inv_det;
    if !(-1e-9..=1.0 + 1e-9).contains(&u) {
        return false;
    }
    let q = cross(t, e1);
    let w = dot(dir, q) * inv_det;
    if !(-1e-9..=1.0 + 1e-9).contains(&(u + w)) {
        return false;
    }
    let dist = dot(e2, q) * inv_det;
    dist > 1e-6
}

/// The whole document as an occluder mesh with a BVH on top.
pub struct Scene {
    tris: Vec<Tri>,
    bvh: Option<Bvh<f64, 3>>,
}

impl Scene {
    pub fn new(mut tris: Vec<Tri>) -> Scene {
        if tris.is_empty() {
            return Scene { tris, bvh: None };
        }
        let bvh = Bvh::build(&mut tris);
        Scene {
            tris,
            bvh: Some(bvh),
        }
    }

    /// Is the ray from `origin` in unit direction `dir` (towards the sun)
    /// unobstructed by the scene?
    pub fn sun_visible(&self, origin: [f64; 3], dir: [f64; 3]) -> bool {
        let Some(ref bvh) = self.bvh else {
            return true;
        };
        let ray = Ray::new(
            Point3::new(origin[0], origin[1], origin[2]),
            Vector3::new(dir[0], dir[1], dir[2]),
        );
        for tri in bvh.traverse(&ray, &self.tris) {
            if ray_hits_triangle(origin, dir, &tri.v) {
                return false;
            }
        }
        true
    }
}

/// Unit vector towards the sun in world axes (x = east, y = north, z = up),
/// from the azimuth (0° = N, clockwise) and apparent zenith angle.
pub fn sun_direction(azimuth_deg: f64, zenith_deg: f64) -> [f64; 3] {
    let az = azimuth_deg.to_radians();
    let el = (90.0 - zenith_deg).to_radians();
    [el.cos() * az.sin(), el.cos() * az.cos(), el.sin()]
}

// ---------------------------------------------------------------------------
// Surface sampling
// ---------------------------------------------------------------------------

/// A sample point on a roof surface, with the unit normal of the triangle it
/// lies on.
#[derive(Debug, Clone, Copy)]
pub struct SamplePoint {
    pub pos: [f64; 3],
    pub normal: [f64; 3],
}

/// Generate sample points for one roof surface (a group of triangles).
///
/// Small surfaces (≤ [`GRID_THRESHOLD_AREA_M2`]) get a single point: the
/// area-weighted centroid, falling back to the largest triangle's centroid
/// when the weighted centroid falls outside the (possibly non-convex) surface.
/// Large surfaces are grid-sampled at ~[`GRID_SPACING_M`] spacing, capped at
/// [`MAX_POINTS_PER_SURFACE`] points by widening the spacing.
pub fn sample_surface(tris: &[Tri]) -> Vec<SamplePoint> {
    let total_area: f64 = tris.iter().map(|t| t.area()).sum();
    if tris.is_empty() || total_area <= 1e-9 {
        return vec![];
    }

    if total_area <= GRID_THRESHOLD_AREA_M2 {
        // Area-weighted centroid + area-weighted normal.
        let mut c = [0.0f64; 3];
        let mut n = [0.0f64; 3];
        for t in tris {
            let a = t.area();
            let tc = t.centroid();
            for k in 0..3 {
                c[k] += a * tc[k];
                n[k] += a * t.normal()[k];
            }
        }
        for k in 0..3 {
            c[k] /= total_area;
            n[k] /= total_area;
        }
        let nlen = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if point_in_tris(c, tris) && nlen > 1e-9 {
            return vec![SamplePoint {
                pos: c,
                normal: [n[0] / nlen, n[1] / nlen, n[2] / nlen],
            }];
        }
        // Fallback: centroid (and normal) of the largest triangle — guaranteed
        // to be on the surface.
        let largest = tris
            .iter()
            .max_by(|a, b| a.area().total_cmp(&b.area()))
            .unwrap();
        return vec![SamplePoint {
            pos: largest.centroid(),
            normal: largest.normal(),
        }];
    }

    // Grid sampling; widen the spacing until the cap is respected (the
    // sqrt-scaling is approximate, so iterate with a small margin).
    let mut spacing = GRID_SPACING_M;
    let mut points = grid_points(tris, spacing);
    let mut iterations = 0;
    while points.len() > MAX_POINTS_PER_SURFACE && iterations < 20 {
        spacing *= ((points.len() as f64) / (MAX_POINTS_PER_SURFACE as f64)).sqrt() * 1.05;
        points = grid_points(tris, spacing);
        iterations += 1;
    }
    points
}

fn grid_points(tris: &[Tri], spacing: f64) -> Vec<SamplePoint> {
    let mut out = Vec::new();
    for t in tris {
        let (a, b, c) = (t.v[0], t.v[1], t.v[2]);
        let ab = sub(b, a);
        let ac = sub(c, a);
        let lab = (ab[0] * ab[0] + ab[1] * ab[1] + ab[2] * ab[2]).sqrt();
        let lac = (ac[0] * ac[0] + ac[1] * ac[1] + ac[2] * ac[2]).sqrt();
        let n = ((lab / spacing).ceil() as usize).max(1);
        let m = ((lac / spacing).ceil() as usize).max(1);
        for i in 1..=n {
            for j in 1..=m {
                let u = i as f64 / (n + 1) as f64;
                let v = j as f64 / (m + 1) as f64;
                if u + v >= 1.0 {
                    continue;
                }
                let pos = [
                    a[0] + u * ab[0] + v * ac[0],
                    a[1] + u * ab[1] + v * ac[1],
                    a[2] + u * ab[2] + v * ac[2],
                ];
                out.push(SamplePoint {
                    pos,
                    normal: t.normal(),
                });
            }
        }
    }
    out
}

/// 2D point-in-mesh test: project onto the plane perpendicular to the mesh's
/// dominant normal axis, then a crossing test per triangle.
fn point_in_tris(p: [f64; 3], tris: &[Tri]) -> bool {
    // Dominant axis from the area-weighted normal.
    let mut n = [0.0f64; 3];
    for t in tris {
        let a = t.area();
        let tn = t.normal();
        for k in 0..3 {
            n[k] += a * tn[k];
        }
    }
    let axis = if n[0].abs() >= n[1].abs() && n[0].abs() >= n[2].abs() {
        0
    } else if n[1].abs() >= n[2].abs() {
        1
    } else {
        2
    };
    let (u, v) = match axis {
        0 => (1usize, 2usize),
        1 => (0usize, 2usize),
        _ => (0usize, 1usize),
    };
    let (pu, pv) = (p[u], p[v]);

    for t in tris {
        let a = (t.v[0][u], t.v[0][v]);
        let b = (t.v[1][u], t.v[1][v]);
        let c = (t.v[2][u], t.v[2][v]);
        let d1 = cross2((b.0 - a.0, b.1 - a.1), (pu - a.0, pv - a.1));
        let d2 = cross2((c.0 - b.0, c.1 - b.1), (pu - b.0, pv - b.1));
        let d3 = cross2((a.0 - c.0, a.1 - c.1), (pu - c.0, pv - c.1));
        let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
        let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
        if !(has_neg && has_pos) {
            return true;
        }
    }
    false
}

fn cross2(a: (f64, f64), b: (f64, f64)) -> f64 {
    a.0 * b.1 - a.1 * b.0
}

// ---------------------------------------------------------------------------
// Astronomy (via solar-positioning / NREL SPA)
// ---------------------------------------------------------------------------

/// Sun position at one timestep: apparent (refraction-corrected) azimuth and
/// zenith in degrees, plus the derived world-space direction and clear-sky DNI.
#[derive(Debug, Clone, Copy)]
pub struct DayStep {
    pub jd: f64,
    pub azimuth: f64,
    pub zenith: f64,
    pub dir: [f64; 3],
    pub dni: f64,
}

/// All sun positions of one day, sampled at midpoints of equal-length
/// intervals between sunrise and sunset.
#[derive(Debug, Clone)]
pub struct DaySteps {
    pub steps: Vec<DayStep>,
    pub daylight_hours: f64,
}

/// The daylight period of a civil date: the sunrise before and the sunset
/// after the site's local solar noon on that date (UT Julian dates).
///
/// Anchoring on local solar noon (rather than the UTC calendar day) is what
/// makes this correct at any longitude: for western longitudes the UTC day
/// also contains the *previous* evening's sunset, which would come before the
/// morning rise. Returns `None` when the sun does not rise (polar night) or
/// not set (polar day).
pub fn sunrise_sunset(
    year: i32,
    month: u32,
    day: u32,
    lat: f64,
    lon: f64,
) -> Result<Option<(f64, f64)>, String> {
    let jd0 = JulianDate::from_utc(year, month, day, 0, 0, 0.0, DELTA_T_S)
        .map_err(|e| format!("Invalid date: {}", e))?
        .julian_date();
    // Approximate local solar noon in UT days (the equation of time shifts
    // this by at most ~16 minutes; the ±1 day search windows absorb it).
    let jd_noon = jd0 + 0.5 - lon / 360.0;
    let loc = Location {
        latitude: lat,
        longitude: lon,
    };
    let events = SolarEvents::new();
    let rise = events
        .next_rise_from_julian(
            jd_noon - 1.0,
            jd_noon,
            loc,
            DELTA_T_S,
            Horizon::SunriseSunset,
        )
        .map_err(|e| format!("Sunrise calculation failed: {}", e))?;
    let set = events
        .next_set_from_julian(
            jd_noon,
            jd_noon + 1.0,
            loc,
            DELTA_T_S,
            Horizon::SunriseSunset,
        )
        .map_err(|e| format!("Sunset calculation failed: {}", e))?;
    Ok(rise.zip(set))
}

/// Timestep sun positions (and clear-sky DNI) for one day. Returns `Ok(None)`
/// when the sun does not rise that day.
pub fn day_steps(
    year: i32,
    month: u32,
    day: u32,
    lat: f64,
    lon: f64,
    altitude_m: f64,
    timestep_min: u32,
) -> Result<Option<DaySteps>, String> {
    let Some((rise, set)) = sunrise_sunset(year, month, day, lat, lon)? else {
        return Ok(None);
    };
    let daylight_hours = (set - rise) * 24.0;
    let n = (((daylight_hours * 60.0) / timestep_min as f64).round() as usize).max(1);
    let span = set - rise;
    let positions = SolarPositions::new();
    let linke = linke_turbidity(lat, month);
    let doy = day_of_year(year, month, day);

    let mut steps = Vec::with_capacity(n);
    for k in 0..n {
        let jd = rise + (k as f64 + 0.5) * span / n as f64;
        let jdate = JulianDate::new(jd, DELTA_T_S).map_err(|e| format!("Invalid time: {}", e))?;
        let pos = positions
            .at_from_julian(
                jdate,
                Location {
                    latitude: lat,
                    longitude: lon,
                },
                altitude_m,
                Some(RefractionCorrection::standard()),
            )
            .map_err(|e| format!("Sun position failed: {}", e))?;
        if pos.elevation_angle() <= 0.0 {
            continue;
        }
        let azimuth = pos.azimuth();
        let zenith = pos.zenith_angle();
        let dni = ineichen_dni(doy, zenith, altitude_m, linke);
        steps.push(DayStep {
            jd,
            azimuth,
            zenith,
            dir: sun_direction(azimuth, zenith),
            dni,
        });
    }

    Ok(Some(DaySteps {
        steps,
        daylight_hours,
    }))
}

// ---------------------------------------------------------------------------
// Clear-sky irradiance (Ineichen)
// ---------------------------------------------------------------------------

/// Extraterrestrial normal irradiance (W/m²) with the annual eccentricity
/// correction.
fn dni_extra(day_of_year: u32) -> f64 {
    let b = 2.0 * std::f64::consts::PI * (day_of_year as f64 - 1.0) / 365.0;
    1367.0 * (1.0 + 0.033 * b.cos())
}

/// Kasten–Young relative optical air mass (apparent zenith, degrees).
fn relative_airmass(zenith_deg: f64) -> f64 {
    if zenith_deg >= 90.0 {
        return f64::INFINITY;
    }
    let cos_z = zenith_deg.to_radians().cos();
    1.0 / (cos_z + 0.50572 * (96.07995 - zenith_deg).powf(-1.6364))
}

fn absolute_airmass(zenith_deg: f64, altitude_m: f64) -> f64 {
    let pressure = 101325.0 * (1.0 - 2.25577e-5 * altitude_m).powf(5.25588);
    relative_airmass(zenith_deg) * pressure / 101325.0
}

/// Ineichen/Perez (2002) clear-sky direct normal irradiance (W/m²).
pub fn ineichen_dni(day_of_year: u32, zenith_deg: f64, altitude_m: f64, linke: f64) -> f64 {
    if zenith_deg >= 90.0 {
        return 0.0;
    }
    let i0 = dni_extra(day_of_year);
    let am = absolute_airmass(zenith_deg, altitude_m);
    if !am.is_finite() || am <= 0.0 {
        return 0.0;
    }
    let h = altitude_m.max(0.0);
    let tl = linke;
    let fh1 = (-h / 8000.0).exp();
    let fh2 = (-h / 1250.0).exp();
    let cos_z = zenith_deg.to_radians().cos().max(0.01);

    // GHI (needed for the DNI consistency cap).
    let cg1 = 5.09e-5 * h + 0.868;
    let cg2 = 3.92e-5 * h + 0.0387;
    let ghi = cg1 * i0 * cos_z * (-cg2 * am * (fh1 + fh2 * (tl - 1.0))).exp();

    // DNI.
    let b = 0.664 + 0.163 / fh1;
    let bnci = i0 * (b * (-0.09 * am * (tl - 1.0)).exp()).max(0.0);
    let ratio = (1.0 - (0.1 - 0.2 * (-tl).exp()) / (0.1 + 0.882 / fh1)) / cos_z;
    let dni = bnci.min(ghi * ratio.max(0.0));

    dni.max(0.0)
}

// ---------------------------------------------------------------------------
// Integration
// ---------------------------------------------------------------------------

/// Result of integrating one surface over the input day(s).
#[derive(Debug, Clone, Copy, Default)]
pub struct SurfaceResult {
    /// Mean hours of direct sun per day, averaged over the sample points and
    /// weighted by the day weights.
    pub sun_hours: f64,
    /// Mean clear-sky direct beam energy (Wh/m²), same averaging.
    pub direct_wh: f64,
}

/// Integrate sun-hours (and optionally direct beam Wh) for one surface's
/// sample points over `days`: a list of `(weight_in_days, &DaySteps)`.
///
/// The returned values are the **weighted sums** over the input days: for a
/// single day pass `[(1.0, &steps)]` to get that day's values; for the annual
/// integration pass the 12 representative days weighted by month length to get
/// annual totals (h/year, Wh/m²/year).
pub fn evaluate_surface(
    scene: &Scene,
    samples: &[SamplePoint],
    days: &[(f64, &DaySteps)],
    irradiance: bool,
) -> SurfaceResult {
    if samples.is_empty() || days.is_empty() {
        return SurfaceResult::default();
    }
    let mut hours_sum = 0.0;
    let mut wh_sum = 0.0;

    for sample in samples {
        let origin_base = sample.pos;
        for (weight, day) in days {
            let n = day.steps.len();
            if n == 0 {
                continue;
            }
            let dt_hours = day.daylight_hours / n as f64;
            let mut sunny = 0usize;
            let mut wh = 0.0;
            for step in &day.steps {
                let origin = [
                    origin_base[0] + sample.normal[0] * ORIGIN_OFFSET_M,
                    origin_base[1] + sample.normal[1] * ORIGIN_OFFSET_M,
                    origin_base[2] + sample.normal[2] * ORIGIN_OFFSET_M,
                ];
                if scene.sun_visible(origin, step.dir) {
                    sunny += 1;
                    if irradiance {
                        let cos_aoi = dot(sample.normal, step.dir);
                        if cos_aoi > 0.0 {
                            wh += step.dni * cos_aoi * dt_hours;
                        }
                    }
                }
            }
            let frac = sunny as f64 / n as f64;
            hours_sum += weight * frac * day.daylight_hours;
            wh_sum += weight * wh;
        }
    }

    // Mean over the sample points (the day weights are NOT normalized away:
    // their sum encodes the integration period).
    let n_samples = samples.len() as f64;
    SurfaceResult {
        sun_hours: hours_sum / n_samples,
        direct_wh: wh_sum / n_samples,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_relative_airmass() {
        // Kasten–Young at zenith 0 is ≈ 0.9997, not exactly 1.
        assert!((relative_airmass(0.0) - 1.0).abs() < 1e-3);
        let am60 = relative_airmass(60.0);
        assert!((am60 - 1.994).abs() < 0.01, "AM at 60° zenith = {}", am60);
        assert!(relative_airmass(95.0).is_infinite());
    }

    #[test]
    fn test_ineichen_dni_plausible() {
        // Hand-computed reference values (h = 0, TL = 3, I0 at doy 172).
        let dni0 = ineichen_dni(172, 0.0, 0.0, 3.0);
        assert!(dni0 > 850.0 && dni0 < 980.0, "DNI at zenith 0° = {}", dni0);
        let dni60 = ineichen_dni(172, 60.0, 0.0, 3.0);
        assert!(
            dni60 > 700.0 && dni60 < 800.0,
            "DNI at zenith 60° = {}",
            dni60
        );
        assert_eq!(ineichen_dni(172, 95.0, 0.0, 3.0), 0.0);
        // Turbidity reduces DNI.
        assert!(ineichen_dni(172, 30.0, 0.0, 5.0) < ineichen_dni(172, 30.0, 0.0, 3.0));
    }

    #[test]
    fn test_sun_direction() {
        // South (az 180°), zenith 60° → pointing north-down-up mix:
        // elevation 30°, so N component = -cos(30°), up = sin(30°).
        let d = sun_direction(180.0, 60.0);
        assert!(d[0].abs() < 1e-9);
        assert!((d[1] + (30f64).to_radians().cos()).abs() < 1e-9);
        assert!((d[2] - 0.5).abs() < 1e-9);
        // East (az 90°) at horizon: +x direction.
        let d = sun_direction(90.0, 90.0);
        assert!((d[0] - 1.0).abs() < 1e-9);
    }

    #[test]
    fn test_ray_triangle() {
        let tri = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]];
        // Straight down from above: hit.
        assert!(ray_hits_triangle([1.0, 1.0, 5.0], [0.0, 0.0, -1.0], &tri));
        // From below: also a hit (double-sided).
        assert!(ray_hits_triangle([1.0, 1.0, -5.0], [0.0, 0.0, 1.0], &tri));
        // Outside the triangle: miss.
        assert!(!ray_hits_triangle(
            [20.0, 20.0, 5.0],
            [0.0, 0.0, -1.0],
            &tri
        ));
        // Parallel ray: miss.
        assert!(!ray_hits_triangle([1.0, 1.0, 5.0], [1.0, 0.0, 0.0], &tri));
        // Behind the origin: no hit.
        assert!(!ray_hits_triangle([1.0, 1.0, -5.0], [0.0, 0.0, -1.0], &tri));
    }

    #[test]
    fn test_scene_shadowing() {
        // An occluding roof at z = 10 (10×10 m) plus a ground roof at z = 0.
        let occluder = Tri::new([0.0, 0.0, 10.0], [10.0, 0.0, 10.0], [0.0, 10.0, 10.0]);
        let ground = Tri::new([0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]);
        let scene = Scene::new(vec![occluder, ground]);
        let up = [0.0, 0.0, 1.0];
        // Point under the occluder looking straight up: blocked.
        assert!(!scene.sun_visible([5.0, 5.0, 0.01], up));
        // Point outside the occluder footprint: clear.
        assert!(scene.sun_visible([15.0, 5.0, 0.01], up));
        // Empty scene: always visible.
        let empty = Scene::new(vec![]);
        assert!(empty.sun_visible([0.0, 0.0, 0.0], up));
    }

    #[test]
    fn test_sample_surface_single_point() {
        // A small square roof made of two triangles.
        let t1 = Tri::new([0.0, 0.0, 5.0], [4.0, 0.0, 5.0], [4.0, 4.0, 5.0]);
        let t2 = Tri::new([0.0, 0.0, 5.0], [4.0, 4.0, 5.0], [0.0, 4.0, 5.0]);
        let pts = sample_surface(&[t1, t2]);
        assert_eq!(pts.len(), 1);
        let p = pts[0];
        // Centroid of the 4×4 square.
        assert!((p.pos[0] - 2.0).abs() < 1e-9);
        assert!((p.pos[1] - 2.0).abs() < 1e-9);
        assert!((p.pos[2] - 5.0).abs() < 1e-9);
        assert!((p.normal[2] - 1.0).abs() < 1e-9);
    }

    #[test]
    fn test_sample_surface_grid_cap() {
        // A large 100×100 m flat roof: grid-sampled, capped at 200 points.
        let t1 = Tri::new([0.0, 0.0, 5.0], [100.0, 0.0, 5.0], [100.0, 100.0, 5.0]);
        let t2 = Tri::new([0.0, 0.0, 5.0], [100.0, 100.0, 5.0], [0.0, 100.0, 5.0]);
        let pts = sample_surface(&[t1, t2]);
        assert!(
            (50..=MAX_POINTS_PER_SURFACE).contains(&pts.len()),
            "got {} points",
            pts.len()
        );
        for p in &pts {
            assert!(p.pos[0] >= 0.0 && p.pos[0] <= 100.0);
            assert!(p.pos[1] >= 0.0 && p.pos[1] <= 100.0);
        }
    }

    #[test]
    fn test_sample_surface_l_shape_centroid_fallback() {
        // A non-convex L-shaped surface: the area-weighted centroid may fall
        // outside; the fallback must return a point on the surface.
        // L-shape from squares (0,0)-(2,1) and (0,1)-(1,2), 6 triangles total.
        let mut tris = vec![
            Tri::new([0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [2.0, 1.0, 0.0]),
            Tri::new([0.0, 0.0, 0.0], [2.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
            Tri::new([0.0, 1.0, 0.0], [1.0, 1.0, 0.0], [1.0, 2.0, 0.0]),
            Tri::new([0.0, 1.0, 0.0], [1.0, 2.0, 0.0], [0.0, 2.0, 0.0]),
        ];
        // Area = 3 m² (below threshold) → single point. Force the fallback by
        // making the weighted centroid land in the missing quadrant: scale so
        // area stays small but geometry non-convex — it already is; the
        // centroid (≈ (0.78, 0.78)) lies inside the L, so also test the helper
        // directly with a point in the missing quadrant.
        let pts = sample_surface(&tris);
        assert_eq!(pts.len(), 1);
        assert!(point_in_tris(pts[0].pos, &tris));
        assert!(!point_in_tris([1.8, 1.8, 0.0], &tris));

        // With the threshold lowered conceptually via a big L: grid points
        // must all be inside some triangle.
        tris[0] = Tri::new([0.0, 0.0, 0.0], [200.0, 0.0, 0.0], [200.0, 100.0, 0.0]);
        tris[1] = Tri::new([0.0, 0.0, 0.0], [200.0, 100.0, 0.0], [0.0, 100.0, 0.0]);
        tris[2] = Tri::new([0.0, 100.0, 0.0], [100.0, 100.0, 0.0], [100.0, 200.0, 0.0]);
        tris[3] = Tri::new([0.0, 100.0, 0.0], [100.0, 200.0, 0.0], [0.0, 200.0, 0.0]);
        // Overwrite with an L that has a missing quadrant (100..200, 100..200):
        // triangles 0-1 cover the bottom band, 2-3 the left top; add right top
        // triangle only partially… keep it simple: assert grid points fall on
        // the L (x<200 implies y<100 when x>100).
        for p in sample_surface(&tris) {
            let in_bottom = p.pos[1] < 100.0 + 1e-9;
            let in_left_top = p.pos[0] < 100.0 + 1e-9;
            assert!(
                in_bottom || in_left_top,
                "point in missing quadrant: {:?}",
                p.pos
            );
        }
    }

    #[test]
    fn test_linke_turbidity_latitude() {
        // Mediterranean summer air is hazier than Nordic summer air.
        assert!(linke_turbidity(40.0, 7) > linke_turbidity(60.0, 7));
        // Winter difference is small (no dust events, low sun loads).
        assert!((linke_turbidity(40.0, 1) - linke_turbidity(60.0, 1)).abs() < 0.6);
        // Clamped at the profile ends.
        assert_eq!(linke_turbidity(75.0, 7), linke_turbidity(55.0, 7));
        assert_eq!(linke_turbidity(35.0, 7), linke_turbidity(40.0, 7));
        // Month clamps to the table range.
        assert_eq!(linke_turbidity(52.0, 13), linke_turbidity(52.0, 12));
        assert_eq!(linke_turbidity(52.0, 0), linke_turbidity(52.0, 1));
        // Montréal/Delft mid-latitude check: between the two profiles.
        let delft = linke_turbidity(52.0, 7);
        assert!(linke_turbidity(55.0, 7) < delft && delft < linke_turbidity(40.0, 7));
    }

    #[test]
    fn test_day_steps_equinox() {
        // Delft on 21 March 2025: sunrise ≈ 05:40 UTC, sunset ≈ 17:52 UTC
        // (daylight ≈ 12.2 h). Assert generous bounds.
        let steps = day_steps(2025, 3, 21, 52.01, 4.36, 0.0, SUN_HOURS_TIMESTEP_MIN)
            .unwrap()
            .expect("sun rises on the equinox at 52°N");
        assert!(
            steps.daylight_hours > 11.8 && steps.daylight_hours < 12.6,
            "daylight = {} h",
            steps.daylight_hours
        );
        // 20-min steps over ~12.2 h → ~37 steps.
        assert!(
            (30..=45).contains(&steps.steps.len()),
            "got {} steps",
            steps.steps.len()
        );
        for s in &steps.steps {
            assert!(s.zenith < 90.0);
            assert!(s.dni > 0.0);
        }
        // Midday step: sun roughly south, fairly high.
        let noon = &steps.steps[steps.steps.len() / 2];
        assert!((130.0..=230.0).contains(&noon.azimuth));
    }

    #[test]
    fn test_sunrise_sunset_western_longitude() {
        // Regression: for western longitudes the UTC calendar day also
        // contains the previous evening's sunset, which broke a naive
        // rise/set-in-UTC-day search (rise > set → zero daylight). Anchoring
        // on local solar noon must give rise < set everywhere.
        let (rise, set) = sunrise_sunset(2025, 6, 21, 45.498, -77.5537)
            .unwrap()
            .expect("sun rises in Montréal on the solstice");
        assert!(
            rise < set,
            "rise must precede set (rise {}, set {})",
            rise,
            set
        );
        let daylight = (set - rise) * 24.0;
        assert!(
            daylight > 15.0 && daylight < 16.2,
            "Montréal solstice daylight = {} h",
            daylight
        );
        // And an eastern longitude must keep working.
        let (rise, set) = sunrise_sunset(2025, 6, 21, 52.01, 4.36)
            .unwrap()
            .expect("sun rises in Delft on the solstice");
        assert!(rise < set);
        let daylight = (set - rise) * 24.0;
        assert!(
            daylight > 16.5 && daylight < 17.2,
            "Delft solstice daylight = {} h",
            daylight
        );
    }

    #[test]
    fn test_day_steps_polar_night() {
        // 21 December at 70°N: no sunrise. Not in NW Europe, but the guard
        // must work.
        let steps = day_steps(2025, 12, 21, 70.0, 20.0, 0.0, SUN_HOURS_TIMESTEP_MIN).unwrap();
        assert!(steps.is_none());
    }

    #[test]
    fn test_evaluate_surface_clear_sky_horizontal() {
        // Unobstructed horizontal 1 m² roof at Delft on the equinox: clear-sky
        // direct horizontal irradiation should land around 4–6 kWh/m².
        let tri = Tri::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        let scene = Scene::new(vec![tri]);
        let samples = sample_surface(&[tri]);
        let day = day_steps(2025, 3, 21, 52.01, 4.36, 0.0, SUN_HOURS_TIMESTEP_MIN)
            .unwrap()
            .unwrap();
        let res = evaluate_surface(&scene, &samples, &[(1.0, &day)], true);
        assert!(
            res.sun_hours > 10.0 && res.sun_hours <= 12.6,
            "sun hours = {}",
            res.sun_hours
        );
        let kwh = res.direct_wh / 1000.0;
        assert!(kwh > 3.0 && kwh < 7.0, "direct = {} kWh/m²", kwh);
    }

    #[test]
    fn test_day_of_year_and_month_lengths() {
        assert_eq!(day_of_year(2025, 1, 1), 1);
        assert_eq!(day_of_year(2025, 3, 21), 80);
        assert_eq!(day_of_year(2025, 12, 31), 365);
        assert_eq!(day_of_year(2024, 12, 31), 366); // 2024 is a leap year
        assert_eq!(days_in_month(2025, 2), 28);
        assert_eq!(days_in_month(2024, 2), 29);
    }
}
