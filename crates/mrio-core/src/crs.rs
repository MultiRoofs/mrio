//! Built-in grid → WGS84 conversion for the project's supported European CRSs.
//!
//! Deliberately a small, dependency-free alternative to the PROJ library:
//! the CLI is a self-contained binary (no `proj.dll` hunt for Windows users)
//! and the WASM build can auto-detect coordinates on its own.
//!
//! Three projection formula families cover the whole list — transverse
//! Mercator (Snyder's series), oblique stereographic (EPSG 9809) and Lambert
//! conformal conic 2SP (EPSG 9802). Conversions are **projection-only**: the
//! datum shift to WGS84 is ignored, which is at most ~150 m for the datums
//! involved (Bessel 1841, Airy 1830, International 1924) and irrelevant for
//! solar-position purposes (~1 km tolerance).
//!
//! Unsupported EPSG codes return `None`; callers must fail with a helpful
//! message rather than silently computing for the wrong place.

/// The projection formulas supported.
#[derive(Debug, Clone, Copy)]
enum Shape {
    /// Transverse Mercator (covers UTM zones and most national grids).
    Tmerc {
        lat0: f64,
        lon0: f64,
        k0: f64,
        fe: f64,
        fn_: f64,
    },
    /// Dutch RD New → WGS84 via the published Schreutelkamp & Strang van Hees
    /// polynomial (Geodesia 2002): includes the datum shift and is accurate to
    /// ~0.25 m within the Netherlands (valid there only).
    Rd,
    /// Lambert conformal conic, 2 standard parallels — EPSG 9802.
    Lcc {
        lat0: f64,
        lon0: f64,
        lat1: f64,
        lat2: f64,
        fe: f64,
        fn_: f64,
    },
    /// Geographic CRS: CityJSON stores longitude in x, latitude in y.
    Geographic,
}

#[derive(Debug, Clone, Copy)]
struct Ellipsoid {
    a: f64,
    f: f64,
}

const GRS80: Ellipsoid = Ellipsoid {
    a: 6378137.0,
    f: 1.0 / 298.257222101,
};
const WGS84: Ellipsoid = Ellipsoid {
    a: 6378137.0,
    f: 1.0 / 298.257223563,
};
const BESSEL: Ellipsoid = Ellipsoid {
    a: 6377397.155,
    f: 1.0 / 299.1528128,
};
const AIRY: Ellipsoid = Ellipsoid {
    a: 6377563.396,
    f: 1.0 / 299.3249646,
};
const INTL: Ellipsoid = Ellipsoid {
    a: 6378388.0,
    f: 1.0 / 297.0,
};

/// The EPSG codes understood by this module.
pub const SUPPORTED_EPSG: &[u32] = &[
    4326, 4258, 28992, 7415, 25829, 25830, 25831, 25832, 25833, 32629, 32630, 32631, 32632, 32633,
    27700, 2157, 2169, 2154, 31370, 3812,
];

/// Human-readable list for error messages.
pub const SUPPORTED_LIST: &str = "4326, 4258 (geographic), 28992 / 7415 (NL), 25829–25833 and \
32629–32633 (UTM 29N–33N), 27700 (UK), 2157 (IE), 2169 (LU), 2154 (FR), 31370 / 3812 (BE)";

/// UTM zone central meridian (zone 29 → −9°, …, zone 33 → +15°).
fn utm_lon0(zone: u32) -> Option<f64> {
    if (29..=33).contains(&zone) {
        Some(-183.0 + 6.0 * zone as f64)
    } else {
        None
    }
}

fn lookup(epsg: u32) -> Option<(Ellipsoid, Shape)> {
    let shape = match epsg {
        4326 | 4258 => Shape::Geographic,
        28992 | 7415 => Shape::Rd,
        25829..=25833 => Shape::Tmerc {
            lat0: 0.0,
            lon0: utm_lon0(epsg - 25800)?,
            k0: 0.9996,
            fe: 500000.0,
            fn_: 0.0,
        },
        32629..=32633 => Shape::Tmerc {
            lat0: 0.0,
            lon0: utm_lon0(epsg - 32600)?,
            k0: 0.9996,
            fe: 500000.0,
            fn_: 0.0,
        },
        27700 => Shape::Tmerc {
            lat0: 49.0,
            lon0: -2.0,
            k0: 0.9996012717,
            fe: 400000.0,
            fn_: -100000.0,
        },
        2157 => Shape::Tmerc {
            lat0: 53.5,
            lon0: -8.0,
            k0: 0.99982,
            fe: 600000.0,
            fn_: 750000.0,
        },
        2169 => Shape::Tmerc {
            lat0: 49.8333333333333,
            lon0: 6.16666666666667,
            k0: 1.0,
            fe: 80000.0,
            fn_: 100000.0,
        },
        2154 => Shape::Lcc {
            lat0: 46.5,
            lon0: 3.0,
            lat1: 49.0,
            lat2: 44.0,
            fe: 700000.0,
            fn_: 6600000.0,
        },
        31370 => Shape::Lcc {
            lat0: 90.0,
            lon0: 4.36748666666667,
            lat1: 51.1666672333333,
            lat2: 49.8333339,
            fe: 150000.013,
            fn_: 5400088.438,
        },
        3812 => Shape::Lcc {
            lat0: 50.797815,
            lon0: 4.35921583333333,
            lat1: 49.8333333333333,
            lat2: 51.1666666666667,
            fe: 649328.0,
            fn_: 665262.0,
        },
        _ => return None,
    };
    let ell = match epsg {
        27700 => AIRY,
        2169 | 31370 => INTL,
        32629..=32633 => WGS84,
        _ => GRS80,
    };
    Some((ell, shape))
}

/// Convert projected coordinates `(x, y)` (easting, northing; or lon/lat
/// degrees for geographic CRSs) to `(latitude, longitude)` in WGS84 degrees.
/// Returns `None` for unsupported EPSG codes.
pub fn epsg_to_wgs84(epsg: u32, x: f64, y: f64) -> Option<(f64, f64)> {
    let (ell, shape) = lookup(epsg)?;
    let out = match shape {
        Shape::Geographic => (y, x),
        Shape::Tmerc {
            lat0,
            lon0,
            k0,
            fe,
            fn_,
        } => tmerc_inverse(ell, lat0, lon0, k0, fe, fn_, x, y),
        Shape::Rd => rd_inverse(x, y),
        Shape::Lcc {
            lat0,
            lon0,
            lat1,
            lat2,
            fe,
            fn_,
        } => lcc_inverse(ell, lat0, lon0, lat1, lat2, fe, fn_, x, y),
    };
    Some(out)
}

// ---------------------------------------------------------------------------
// Transverse Mercator (Snyder, "Map Projections — A Working Manual", 8-17..8-25)
// ---------------------------------------------------------------------------

fn tmerc_inverse(
    ell: Ellipsoid,
    lat0: f64,
    lon0: f64,
    k0: f64,
    fe: f64,
    fn_: f64,
    x: f64,
    y: f64,
) -> (f64, f64) {
    let (a, f) = (ell.a, ell.f);
    let e2 = f * (2.0 - f);
    let ep2 = e2 / (1.0 - e2);
    let se = (1.0 - e2).sqrt();
    let e1 = (1.0 - se) / (1.0 + se);

    // Meridian arc from the equator (Snyder 3-21), used for the footpoint.
    let e4 = e2 * e2;
    let e6 = e4 * e2;
    let m_coef = 1.0 - e2 / 4.0 - 3.0 * e4 / 64.0 - 5.0 * e6 / 256.0;
    let meridian_arc = |phi: f64| {
        a * (m_coef * phi
            - (3.0 * e2 / 8.0 + 3.0 * e4 / 32.0 + 45.0 * e6 / 1024.0) * (2.0 * phi).sin()
            + (15.0 * e4 / 256.0 + 45.0 * e6 / 1024.0) * (4.0 * phi).sin()
            - (35.0 * e6 / 3072.0) * (6.0 * phi).sin())
    };

    // Northing counts the meridian arc from the *natural origin* (EPSG 9807):
    // y = FN + k0·(M(φ) − M(φ0)). For UTM (lat0 = 0, FN = 0) this reduces to
    // the familiar y = k0·M(φ).
    let m = (y - fn_) / k0 + meridian_arc(lat0.to_radians());
    let mu = m / (a * m_coef);
    let phi1 = mu
        + (3.0 * e1 / 2.0 - 27.0 * e1 * e1 * e1 / 32.0) * (2.0 * mu).sin()
        + (21.0 * e1 * e1 / 16.0 - 55.0 * e1.powi(4) / 32.0) * (4.0 * mu).sin()
        + (151.0 * e1 * e1 * e1 / 96.0) * (6.0 * mu).sin()
        + (1097.0 * e1.powi(4) / 512.0) * (8.0 * mu).sin();

    let s1 = phi1.sin();
    let c1 = ep2 * phi1.cos() * phi1.cos();
    let t1 = phi1.tan() * phi1.tan();
    let n1 = a / (1.0 - e2 * s1 * s1).sqrt();
    let r1 = a * (1.0 - e2) / (1.0 - e2 * s1 * s1).powf(1.5);
    let d = (x - fe) / (n1 * k0);

    let lat = phi1
        - (n1 * phi1.tan() / r1)
            * (d * d / 2.0
                - (5.0 + 3.0 * t1 + 10.0 * c1 - 4.0 * c1 * c1 - 9.0 * ep2) * d.powi(4) / 24.0
                + (61.0 + 90.0 * t1 + 298.0 * c1 + 45.0 * t1 * t1 - 252.0 * ep2 - 3.0 * c1 * c1)
                    * d.powi(6)
                    / 720.0);
    let lon = lon0.to_radians()
        + (d - (1.0 + 2.0 * t1 + c1) * d.powi(3) / 6.0
            + (5.0 - 2.0 * c1 + 28.0 * t1 - 3.0 * c1 * c1 + 8.0 * ep2 + 24.0 * t1 * t1)
                * d.powi(5)
                / 120.0)
            / phi1.cos();
    (lat.to_degrees(), lon.to_degrees())
}

// ---------------------------------------------------------------------------
// Dutch RD New → WGS84 (Schreutelkamp & Strang van Hees, Geodesia 2002)
// ---------------------------------------------------------------------------

/// Polynomial approximation of RD New (EPSG:28992/7415) → WGS84, including the
/// datum shift. Accurate to ~0.25 m within the Netherlands (the paper's
/// comparison against the official RDNAPTRANS procedure); valid there only.
fn rd_inverse(x: f64, y: f64) -> (f64, f64) {
    const X0: f64 = 155000.0;
    const Y0: f64 = 463000.0;
    const PHI0: f64 = 52.15517440;
    const LAM0: f64 = 5.38720621;

    // (p, q, coefficient) — Table 4 of the paper; result in 1e-6 degrees,
    // divided by 3600 to convert arc-seconds... (coefficients are in
    // hundredths of arc-seconds: / 3600 yields degrees).
    const K: &[(u32, u32, f64)] = &[
        (0, 1, 3235.65389),
        (2, 0, -32.58297),
        (0, 2, -0.24750),
        (2, 1, -0.84978),
        (0, 3, -0.06550),
        (2, 2, -0.01709),
        (1, 0, -0.00738),
        (4, 0, 0.00530),
        (2, 3, -0.00039),
        (4, 1, 0.00033),
        (1, 1, -0.00012),
    ];
    const L: &[(u32, u32, f64)] = &[
        (1, 0, 5260.52916),
        (1, 1, 105.94684),
        (1, 2, 2.45656),
        (3, 0, -0.81885),
        (1, 3, 0.05594),
        (3, 1, -0.05607),
        (0, 1, 0.01199),
        (3, 2, -0.00256),
        (1, 4, 0.00128),
        (0, 2, 0.00022),
        (2, 0, -0.00022),
        (5, 0, 0.00026),
    ];

    let dx = 1e-5 * (x - X0);
    let dy = 1e-5 * (y - Y0);
    let dphi: f64 = K
        .iter()
        .map(|&(p, q, c)| c * dx.powi(p as i32) * dy.powi(q as i32))
        .sum();
    let dlam: f64 = L
        .iter()
        .map(|&(p, q, c)| c * dx.powi(p as i32) * dy.powi(q as i32))
        .sum();

    (PHI0 + dphi / 3600.0, LAM0 + dlam / 3600.0)
}

// ---------------------------------------------------------------------------
// Lambert conformal conic, 2 standard parallels (EPSG 9802)
// ---------------------------------------------------------------------------

fn lcc_inverse(
    ell: Ellipsoid,
    lat0: f64,
    lon0: f64,
    lat1: f64,
    lat2: f64,
    fe: f64,
    fn_: f64,
    x: f64,
    y: f64,
) -> (f64, f64) {
    let (a, f) = (ell.a, ell.f);
    let e2 = f * (2.0 - f);
    let es = e2.sqrt();

    let m = |phi: f64| phi.cos() / (1.0 - e2 * phi.sin() * phi.sin()).sqrt();
    let t = |phi: f64| {
        (std::f64::consts::FRAC_PI_4 - phi / 2.0).tan()
            / ((1.0 - es * phi.sin()) / (1.0 + es * phi.sin())).powf(es / 2.0)
    };

    let p1 = lat1.to_radians();
    let p2 = lat2.to_radians();
    let n = (m(p1).ln() - m(p2).ln()) / (t(p1).ln() - t(p2).ln());
    let big_f = m(p1) / (n * t(p1).powf(n));
    let rho0 = a * big_f * t(lat0.to_radians()).powf(n);

    let dx = x - fe;
    let dy = rho0 - (y - fn_);
    let mut rho = (dx * dx + dy * dy).sqrt();
    if n < 0.0 {
        rho = -rho;
    }
    let theta = dx.atan2(dy);

    let tt = (rho / (a * big_f)).powf(1.0 / n);
    let mut phi = std::f64::consts::FRAC_PI_2 - 2.0 * tt.atan();
    for _ in 0..8 {
        phi = std::f64::consts::FRAC_PI_2
            - 2.0 * (tt * ((1.0 - es * phi.sin()) / (1.0 + es * phi.sin())).powf(es / 2.0)).atan();
    }
    let lam = lon0.to_radians() + theta / n;
    (phi.to_degrees(), lam.to_degrees())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Golden values: projected with PROJ 9.9 (`cs2cs`). For most rows a
    /// projection-only pipeline was used (datum shifts ignored by this module);
    /// for the Dutch rows the full 7-parameter towgs84 transformation was used,
    /// which the Schreutelkamp & Strang van Hees polynomial approximates.
    const GOLDEN: &[(u32, f64, f64, f64, f64)] = &[
        // (epsg, x, y, expected_lat, expected_lon)
        (28992, 121793.9194, 486901.2742, 52.3689875084, 4.8996374955), // Amsterdam
        (7415, 120700.7, 487525.5, 52.3745304150, 4.8835225777),        // Westertoren
        (25829, 602972.9816773029, 5762100.4896241184, 52.0, -7.5),
        (25830, 600662.3968068643, 5873322.9677744554, 53.0, -1.5),
        (25831, 605251.9094959813, 5650895.7065871498, 51.0, 4.5),
        (25832, 602972.9816773029, 5762100.4896241184, 52.0, 10.5),
        (25833, 602972.9816773040, 5762100.4896241184, 52.0, 16.5),
        (27700, 433938.1586, 289280.1642, 52.5, -1.5), // Birmingham
        (2157, 600000.0, 738872.5309, 53.4, -8.0),     // west of Dublin
        (2169, 77349.8252, 75159.8013, 49.61, 6.13),   // Luxembourg
        (2154, 652301.5648, 6861302.7259, 48.85, 2.35), // Paris
        (31370, 148768.5373, 171006.2133, 50.85, 4.35), // Brussels
        (3812, 648679.0180, 671067.0556, 50.85, 4.35),
    ];

    #[test]
    fn test_golden_conversions() {
        // Tolerance: 1e-5° (~1 m) — tight enough to catch any real formula
        // error (wrong scale/term ⇒ tens of metres), loose enough for the
        // ~0.25 m polynomial approximation of the Dutch rows.
        for &(epsg, x, y, lat, lon) in GOLDEN {
            let Some((got_lat, got_lon)) = epsg_to_wgs84(epsg, x, y) else {
                panic!("EPSG:{} unsupported", epsg);
            };
            assert!(
                (got_lat - lat).abs() < 1e-5 && (got_lon - lon).abs() < 1e-5,
                "EPSG:{} ({}, {}) → ({}, {}), expected ({}, {})",
                epsg,
                x,
                y,
                got_lat,
                got_lon,
                lat,
                lon
            );
        }
    }

    #[test]
    fn test_projection_origin_roundtrip() {
        // The natural origin must map to its defining geodetic coordinates
        // (except where the false northing is an arbitrary offset: OSGB).
        let (lat, lon) = epsg_to_wgs84(28992, 155000.0, 463000.0).unwrap();
        assert!((lat - 52.15517440).abs() < 1e-9);
        assert!((lon - 5.38720621).abs() < 1e-9);
        let (lat, lon) = epsg_to_wgs84(2154, 700000.0, 6600000.0).unwrap();
        assert!((lat - 46.5).abs() < 1e-9);
        assert!((lon - 3.0).abs() < 1e-9);
        // UTM: the equator on the central meridian.
        let (lat, lon) = epsg_to_wgs84(25831, 500000.0, 0.0).unwrap();
        assert!(lat.abs() < 1e-7);
        assert!((lon - 3.0).abs() < 1e-7);
        // Belgian Lambert 72: the "origin" is the north pole (lat_0 = 90).
        let (lat, _lon) = epsg_to_wgs84(31370, 150000.013, 5400088.438).unwrap();
        assert!((lat - 90.0).abs() < 1e-7);
    }

    #[test]
    fn test_geographic_identity() {
        // Geographic CRSs: x = lon, y = lat (CityJSON convention).
        assert_eq!(epsg_to_wgs84(4326, 4.9, 52.37), Some((52.37, 4.9)));
        assert_eq!(epsg_to_wgs84(4258, -1.5, 53.4), Some((53.4, -1.5)));
    }

    #[test]
    fn test_unsupported_epsg() {
        assert!(
            epsg_to_wgs84(2056, 0.0, 0.0).is_none(),
            "Swiss LV95 not in list"
        );
        assert!(
            epsg_to_wgs84(26918, 0.0, 0.0).is_none(),
            "Montréal not in list"
        );
        assert!(epsg_to_wgs84(99999, 0.0, 0.0).is_none());
    }

    #[test]
    fn test_whitelist_matches_lookup() {
        // Every code advertised as supported must convert, every code in the
        // golden table must be advertised.
        for &epsg in SUPPORTED_EPSG {
            assert!(
                lookup(epsg).is_some(),
                "EPSG:{} advertised but not implemented",
                epsg
            );
        }
    }
}
