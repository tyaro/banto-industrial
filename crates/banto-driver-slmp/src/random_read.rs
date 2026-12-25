//! One random read (0403) for tags that must be read together (#1670,
//! docs/hub/read-now-together-design.md §3). Only `plan_read_together` comes
//! here, and only when the ordinary plan needs two steps or more: one request
//! carries word and bit devices at any distance.
//!
//! What a tag becomes:
//!
//! - one word, or a bit in a word: one word point;
//! - two words: one double word point; a string: a double word point per two
//!   words and a word point for an odd last one;
//! - a bit device: the word point of the 16 points around it, starting at a
//!   multiple of 16 so that the read never runs past the end of the device.
//!
//! Equal points are asked for once. The values come out of
//! `frame_conn::word_value`, as those of a bulk read do.

use banto_driver_api::{
    DataType, FatalError, ItemError, Planned, RawValue, Step, TagKind, TagSpec, WordOrder,
};
use banto_plc::{Address, SlmpAccess};

use crate::frame::{self, Point, RandomPoints, Route, Series};
use crate::frame_conn::{broken_plan, word_value};

/// The points that make up one spec, lower number first.
struct Pieces {
    points: Vec<Piece>,
    /// The bit of the one word, for a bit tag.
    bit: Option<u8>,
}

enum Piece {
    Word(Point),
    Dword(Point),
}

/// `None` for a combination this driver does not read.
fn pieces(spec: &TagSpec) -> Option<Pieces> {
    let (device, number, bit) = Address::parse_slmp(&spec.address.canonical)
        .ok()?
        .as_slmp()?;
    let one_word = |number, bit| Pieces {
        points: vec![Piece::Word(Point { device, number })],
        bit: Some(bit),
    };
    let is_bit = spec.kind == TagKind::Numeric(DataType::Bit);
    match (device.access(), bit) {
        (SlmpAccess::Bit, None) if is_bit => {
            let bit = number % 16;
            Some(one_word(number - bit, bit as u8))
        }
        (SlmpAccess::Word, Some(bit)) if is_bit => Some(one_word(number, bit)),
        (SlmpAccess::Word, None) if !is_bit => {
            let width = crate::base::occupancy(device, None, &spec.kind).count;
            let points = (0..width)
                .step_by(2)
                .map(|at| {
                    let point = Point {
                        device,
                        number: number + at,
                    };
                    if at + 1 < width {
                        Piece::Dword(point)
                    } else {
                        Piece::Word(point)
                    }
                })
                .collect();
            Some(Pieces { points, bit: None })
        }
        _ => None,
    }
}

/// The one step that reads all of `specs`, or `None` when they do not fit.
pub(crate) fn plan(route: &Route, series: Series, specs: &[TagSpec]) -> Option<Planned> {
    let mut points = RandomPoints::default();
    for spec in specs {
        for piece in pieces(spec)?.points {
            let (list, point) = match piece {
                Piece::Word(p) => (&mut points.words, p),
                Piece::Dword(p) => (&mut points.dwords, p),
            };
            if !list.contains(&point) {
                list.push(point);
            }
        }
        points.check(series).ok()?;
    }
    let send = frame::random_read(route, series, &points).ok()?;
    let step = Step::new(
        send,
        frame::response_rule(),
        frame::max_response_len(points.data_len()),
    );
    let count = u32::try_from(specs.len()).ok()?;
    Some(Planned::new(step, (0..count).collect()))
}

/// The values of `covers` out of the answer's `data` to a read of `points`.
/// A spec whose points were not asked for is a broken plan.
pub(crate) fn decode(
    points: &RandomPoints,
    data: &[u8],
    covers: &[u32],
    specs: &[TagSpec],
    order: WordOrder,
) -> Result<Vec<Result<RawValue, ItemError>>, FatalError> {
    let (words, dwords) = frame::random_data(data, points)?;
    covers
        .iter()
        .map(|&cover| {
            let spec = specs
                .get(cover as usize)
                .ok_or_else(|| broken_plan(format_args!("covers の添字 {cover} が specs の外")))?;
            let canonical = &spec.address.canonical;
            let missing = || {
                broken_plan(format_args!(
                    "{canonical} はこのランダム読出しに入っていない"
                ))
            };
            let pieces = pieces(spec).ok_or_else(missing)?;
            let mut run: Vec<u16> = Vec::new();
            for piece in &pieces.points {
                let (list, point) = match piece {
                    Piece::Word(p) => (&points.words, p),
                    Piece::Dword(p) => (&points.dwords, p),
                };
                let at = list.iter().position(|p| p == point).ok_or_else(missing)?;
                match piece {
                    Piece::Word(_) => run.push(words[at]),
                    Piece::Dword(_) => run.extend(dwords[at]),
                }
            }
            word_value(&run, pieces.bit, spec, order)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use banto_driver_api::{DriverBase, FrameConnection, FrameDriver, Settings, StringEncoding};
    use banto_plc::slmp::simulator::Simulator;
    use banto_plc::SlmpDevice::{self, *};

    use super::*;
    use crate::SlmpDriver;

    fn conn(cpu: &str, order: &str) -> Box<dyn FrameConnection> {
        let settings = [
            ("host", "h"),
            ("port", "1"),
            ("cpu_type", cpu),
            ("word_order", order),
        ];
        SlmpDriver
            .create_connection(&Settings::from_pairs(settings).unwrap())
            .unwrap()
    }

    fn n(data_type: DataType) -> TagKind {
        TagKind::numeric(data_type)
    }

    fn string(words: u16) -> TagKind {
        TagKind::string(words, StringEncoding::ShiftJis)
    }

    fn spec(text: &str, kind: TagKind) -> TagSpec {
        TagSpec::new(SlmpDriver.parse_address(text, &kind).unwrap(), kind)
    }

    fn bits(texts: &[&str]) -> Vec<TagSpec> {
        texts.iter().map(|t| spec(t, n(DataType::Bit))).collect()
    }

    fn u16s(texts: &[&str]) -> Vec<TagSpec> {
        texts.iter().map(|t| spec(t, n(DataType::U16))).collect()
    }

    fn series(cpu: &str) -> Series {
        crate::parse_cpu_type(cpu).into()
    }

    /// The points of a plan that is one 0403 of everything.
    fn random(cpu: &str, specs: &[TagSpec]) -> RandomPoints {
        let plan = conn(cpu, "low_high").plan_read_together(specs).unwrap();
        assert_eq!(plan.len(), 1, "{specs:?}");
        assert_eq!(plan[0].covers, (0..specs.len() as u32).collect::<Vec<_>>());
        let points = frame::parse_random_read(&plan[0].step.send, series(cpu))
            .unwrap_or_else(|| panic!("not a 0403: {specs:?}"));
        assert_eq!(
            plan[0].step.max_len,
            frame::max_response_len(points.data_len())
        );
        points
    }

    fn list(points: &[Point]) -> Vec<(SlmpDevice, u32)> {
        points.iter().map(|p| (p.device, p.number)).collect()
    }

    #[test]
    fn tags_apart_become_one_random_read() {
        for cpu in ["Q", "R"] {
            for (specs, words, dwords) in [
                (u16s(&["D100", "D3000"]), vec![(D, 100), (D, 3000)], vec![]),
                (
                    bits(&["D100.3", "M103", "X2F", "D100.F", "M111"]),
                    vec![(D, 100), (M, 96), (X, 0x20)],
                    vec![],
                ),
                // Never past the last point of the device.
                (
                    bits(&["M8191", "M0", "M16777215"]),
                    vec![(M, 8176), (M, 0), (M, 0xFF_FFF0)],
                    vec![],
                ),
                (
                    vec![
                        spec("D0", string(5)),
                        spec("D2", n(DataType::F32)),
                        spec("D4", n(DataType::I16)),
                        spec("W10", string(2)),
                        spec("W10", n(DataType::U32)),
                    ],
                    vec![(D, 4)],
                    vec![(D, 0), (D, 2), (W, 0x10)],
                ),
            ] {
                let points = random(cpu, &specs);
                assert_eq!(list(&points.words), words);
                assert_eq!(list(&points.dwords), dwords);
            }
        }
    }

    /// One bulk read stays that bulk read, and what 0403 cannot carry keeps
    /// the ordinary plan; the ordinary plan never has a 0403.
    #[test]
    fn the_ordinary_plan_stays_unless_a_random_read_makes_it_one() {
        let far = |count: u32| -> Vec<TagSpec> {
            (0..count)
                .map(|i| spec(&format!("D{}", i * 10), n(DataType::U16)))
                .collect()
        };
        let zr = |count: u32| -> Vec<TagSpec> {
            (0..count)
                .map(|i| spec(&format!("ZR{}", i * 10), n(DataType::U16)))
                .collect()
        };
        let mut refused = spec("D9000", n(DataType::U16));
        refused.kind = n(DataType::Bit);
        let with = |extra: TagSpec| [u16s(&["D0", "D100"]), vec![extra]].concat();
        // (specs, one 0403 on Q, one 0403 on R)
        for (specs, q, r) in [
            (vec![], false, false),
            (u16s(&["D100"]), false, false),
            (bits(&["D100.0", "D100.1", "D100.2"]), false, false),
            (u16s(&["D106", "D100"]), false, false),
            (u16s(&["D107", "D100"]), true, true),
            ([u16s(&["D100"]), bits(&["M100"])].concat(), true, true),
            (far(96), true, true),
            (far(97), true, false),
            (far(192), true, false),
            (far(193), false, false),
            (zr(96), true, true),
            (zr(97), false, false),
            (with(spec("D1000", string(188))), true, true),
            (with(spec("D1000", string(189))), true, false),
            (with(refused), false, false),
            (with(spec("@Label", n(DataType::U16))), false, false),
        ] {
            for (cpu, one) in [("Q", q), ("R", r)] {
                let ordinary = conn(cpu, "low_high").plan_read(&specs).unwrap();
                let together = conn(cpu, "low_high").plan_read_together(&specs).unwrap();
                let random =
                    |p: &Planned| frame::parse_random_read(&p.step.send, series(cpu)).is_some();
                assert!(!ordinary.iter().any(random));
                if one {
                    assert!(together.len() == 1 && random(&together[0]), "{specs:?}");
                } else {
                    assert_eq!(together, ordinary, "{specs:?}");
                }
            }
        }
    }

    /// Every kind reads the same through one 0403 as through a 0401 of its
    /// own.
    #[tokio::test]
    async fn a_random_read_gives_the_values_of_bulk_reads() {
        let sim = Simulator::start().await;
        let pattern = |i: u32| (0x9234 ^ (i * 0x1357)) as u16;
        for i in 0..8 {
            for start in [100, 200, 300, 400, 500, 600, 700] {
                sim.set_word(D, start + i, pattern(start + i));
            }
        }
        for number in [8190, 100, 0x1F] {
            sim.set_bit(M, number, true);
            sim.set_bit(X, number, true);
        }
        let mut specs = vec![
            spec("D700", string(5)),
            spec("D100", n(DataType::I16)),
            spec("D200", n(DataType::U16)),
            spec("D300", n(DataType::I32)),
            spec("D400", n(DataType::U32)),
            spec("D500", n(DataType::F32)),
            spec("D600", string(4)),
            spec("D601", string(1)),
        ];
        specs.extend((0..16).map(|b| spec(&format!("D101.{b:X}"), n(DataType::Bit))));
        specs.extend(bits(&["M8190", "M8191", "M100", "M101", "X1F", "X20"]));
        for cpu in ["Q", "R"] {
            for order in ["low_high", "high_low"] {
                let mut c = conn(cpu, order);
                let plan = c.plan_read_together(&specs).unwrap();
                assert_eq!(plan.len(), 1);
                let answer = sim.respond(&plan[0].step.send);
                let together = c.decode_read(&plan[0], &specs, &answer).unwrap();
                assert!(together.iter().all(Result::is_ok), "{together:?}");
                for (spec, value) in specs.iter().zip(together) {
                    let one = std::slice::from_ref(spec);
                    let plan = c.plan_read(one).unwrap();
                    let answer = sim.respond(&plan[0].step.send);
                    let alone = c.decode_read(&plan[0], one, &answer).unwrap();
                    assert_eq!(alone, [value], "{cpu} {order} {spec:?}");
                }
            }
        }
        sim.stop();
    }

    #[tokio::test]
    async fn a_refusal_is_every_tags_and_a_foreign_step_is_fatal() {
        let sim = Simulator::start().await;
        let specs = [u16s(&["D0"]), bits(&["M5"])].concat();
        let mut c = conn("R", "low_high");
        let plan = c.plan_read_together(&specs).unwrap().remove(0);
        let good = sim.respond(&plan.step.send);

        sim.inject_end_code(M, 0, 0xC05B);
        let refused = c
            .decode_read(&plan, &specs, &sim.respond(&plan.step.send))
            .unwrap();
        assert_eq!(refused.len(), 2);
        assert!(refused
            .iter()
            .all(|r| matches!(r, Err(ItemError::Device(e)) if e.code == 0xC05B)));

        let protocol = |c: &dyn FrameConnection, plan: &Planned, specs: &[TagSpec]| {
            matches!(
                c.decode_read(plan, specs, &good),
                Err(FatalError::Protocol(_))
            )
        };
        assert!(!protocol(&*c, &plan, &specs));
        // Another series, a covers index outside, and specs not asked for.
        assert!(protocol(&*conn("Q", "low_high"), &plan, &specs));
        assert!(protocol(&*c, &plan, &specs[..1]));
        for other in [
            spec("D1", n(DataType::U16)),
            spec("D0", n(DataType::U32)),
            spec("M16", n(DataType::Bit)),
        ] {
            assert!(protocol(&*c, &plan, &[specs[0].clone(), other]));
        }
        sim.stop();
    }
}
