//! Third-person camera placement, kept separate from player interaction rays.

use std::collections::BTreeMap;

use glam::{DVec3, IVec3, Vec3};
use native_session::{SessionWorld, WorldSnapshot};
use native_world::{
    Block,
    collision::{Aabb, block_visual_shape},
    loaded::BlockStateId,
    raycast::{clip_segment, clip_shape},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Perspective {
    #[default]
    First,
    Back,
    Front,
}

impl Perspective {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::First => Self::Back,
            Self::Back => Self::Front,
            Self::Front => Self::First,
        }
    }

    pub(crate) fn detached(self) -> bool {
        self != Self::First
    }
}

pub(crate) struct CameraView {
    /// Position relative to the snapshot's origin.
    pub eye: DVec3,
    pub yaw: f32,
    pub pitch: f32,
    pub direction: Vec3,
}

#[derive(Default)]
pub(crate) struct ThirdPersonCamera {
    pub perspective: Perspective,
    // State IDs are stable for one loaded session. Cache shape resolution so
    // the eight rays do not repeatedly allocate identical block shapes.
    shapes: BTreeMap<BlockStateId, Option<Vec<Aabb>>>,
}

impl ThirdPersonCamera {
    pub(crate) fn view(
        &mut self,
        snapshot: &WorldSnapshot,
        partial: f32,
        yaw: f32,
        pitch: f32,
    ) -> CameraView {
        let (yaw, pitch) = if self.perspective == Perspective::Front {
            (yaw + std::f32::consts::PI, -pitch)
        } else {
            (yaw, pitch)
        };
        let horizontal = pitch.cos();
        let direction = Vec3::new(yaw.sin() * horizontal, pitch.sin(), -yaw.cos() * horizontal);
        let local_eye = snapshot.camera.eye(partial);
        if !self.perspective.detached() {
            return CameraView {
                eye: local_eye,
                yaw,
                pitch,
                direction,
            };
        }
        let origin = snapshot.origin.as_dvec3();
        let eye = local_eye + origin;
        let distance = max_zoom(eye, direction, 4.0, |from, to| {
            clip_segment(from, to, |cell| {
                let shape = match &snapshot.world {
                    SessionWorld::Demo(world) => {
                        let local = cell - snapshot.origin;
                        demo_shape(world.block(local))
                    }
                    SessionWorld::Loaded(world) => {
                        let id = world.block_id(cell.x, cell.y, cell.z).ok_or(())?;
                        if !self.shapes.contains_key(&id) {
                            let shape = world.state(id).and_then(block_visual_shape);
                            // Registries can be very large. Clearing this small cache
                            // preserves bounded memory without changing the result.
                            if self.shapes.len() >= 4096 {
                                self.shapes.clear();
                            }
                            self.shapes.insert(id, shape);
                        }
                        self.shapes.get(&id).and_then(Option::as_deref).ok_or(())?
                    }
                };
                Ok(clip_shape(shape, cell, from, to))
            })
            .map(|hit| hit.map(|hit| hit.location))
        })
        // Unknown or not-yet-loaded blocks cannot safely be treated as air.
        .unwrap_or(0.0);
        let offset = (-direction * distance).as_dvec3();
        CameraView {
            eye: local_eye + offset,
            yaw,
            pitch,
            direction,
        }
    }
}

fn demo_shape(block: Block) -> &'static [Aabb] {
    const FULL: [Aabb; 1] = [Aabb {
        min: Vec3::ZERO,
        max: Vec3::ONE,
    }];
    const LOW: [Aabb; 1] = [Aabb {
        min: Vec3::ZERO,
        max: Vec3::new(1.0, 15.0 / 16.0, 1.0),
    }];
    match block {
        Block::Air => &[],
        Block::DirtPath | Block::Farmland(_) => &LOW,
        _ => &FULL,
    }
}

/// Camera.getMaxZoom probes all eight corners and shortens later rays after
/// each hit. Java measures hits from the central eye, not the ray's corner.
fn max_zoom(
    eye: DVec3,
    forward: Vec3,
    mut distance: f32,
    mut clip: impl FnMut(DVec3, DVec3) -> Result<Option<DVec3>, ()>,
) -> Option<f32> {
    for i in 0..8 {
        let offset = IVec3::new(
            (i & 1) * 2 - 1,
            ((i >> 1) & 1) * 2 - 1,
            ((i >> 2) & 1) * 2 - 1,
        )
        .as_vec3()
            * 0.1;
        let from = eye + offset.as_dvec3();
        let to = from - forward.as_dvec3() * f64::from(distance);
        if let Some(hit) = clip(from, to).ok()? {
            let squared = eye.distance_squared(hit) as f32;
            if squared < distance * distance {
                distance = squared.sqrt();
            }
        }
    }
    Some(distance)
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_session::{GameSession, LocalSession};

    fn run_java_oracle(
        class: &str,
        source_text: &str,
        input: &impl serde::Serialize,
    ) -> serde_json::Value {
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let _verified = native_resources::packs::ResourceStack::open(&game).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths).unwrap();
        let source = temp.path().join(format!("{class}.java"));
        std::fs::write(&source, source_text).unwrap();
        let run = |command: &mut Command| {
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "Java oracle {class} failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&source));
        let input_path = temp.path().join("input.json");
        let output_path = temp.path().join("output.json");
        std::fs::write(&input_path, serde_json::to_vec(input).unwrap()).unwrap();
        run(Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(class)
            .arg(&input_path)
            .arg(&output_path));
        serde_json::from_slice(&std::fs::read(output_path).unwrap()).unwrap()
    }

    #[test]
    fn perspective_cycles_in_java_order() {
        let first = Perspective::default();
        assert_eq!(first.next(), Perspective::Back);
        assert_eq!(first.next().next(), Perspective::Front);
        assert_eq!(first.next().next().next(), first);
    }

    #[test]
    fn zoom_uses_corner_rays_and_measures_from_the_eye() {
        let eye = DVec3::new(10.0, 20.0, 30.0);
        let mut starts = Vec::new();
        let zoom = max_zoom(eye, Vec3::NEG_Z, 4.0, |from, _| {
            starts.push(from);
            Ok((starts.len() == 1).then_some(from + DVec3::Z))
        })
        .unwrap();
        let expected = (eye.distance_squared(starts[0] + DVec3::Z) as f32).sqrt();
        assert_eq!(zoom, expected);
        assert_eq!(starts.len(), 8);
        assert!(
            starts
                .iter()
                .any(|p| p.x > eye.x && p.y > eye.y && p.z > eye.z)
        );
        assert_eq!(max_zoom(eye, Vec3::Z, 4.0, |_, _| Err(())), None);
    }

    #[test]
    fn front_reverses_view_without_mutating_player_look() {
        let session = LocalSession::demo();
        let snapshot = session.snapshot();
        let mut camera = ThirdPersonCamera::default();
        let first = camera.view(&snapshot, 1.0, 0.3, 0.2);
        camera.perspective = Perspective::Front;
        let front = camera.view(&snapshot, 1.0, 0.3, 0.2);
        assert!((first.direction + front.direction).length() < 1.0e-6);
        assert_eq!(snapshot.player.yaw, session.snapshot().player.yaw);
        assert_eq!(front.pitch, -0.2);
    }

    #[test]
    fn snapshot_camera_stops_at_walls_and_handles_rebased_or_missing_worlds() {
        let session = LocalSession::demo();
        let mut snapshot = (*session.snapshot()).clone();
        snapshot.camera =
            native_session::camera::CameraMotion::new(DVec3::new(0.5, 0.0, 0.5), 1.62);
        let mut world = native_world::World::default();
        world.set_block(IVec3::new(0, 1, 2), Block::Stone);
        snapshot.world = SessionWorld::Demo(world.clone());
        let mut camera = ThirdPersonCamera {
            perspective: Perspective::Back,
            ..Default::default()
        };
        let blocked = camera.view(&snapshot, 1.0, 0.0, 0.0);
        assert!(
            blocked.eye.z > 1.0 && blocked.eye.z < 2.1,
            "{}",
            blocked.eye.z
        );
        snapshot.origin = IVec3::new(16_000_000, 0, -16_000_000);
        let rebased = camera.view(&snapshot, 1.0, 0.0, 0.0);
        assert!((blocked.eye - rebased.eye).length() < 1.0e-5);
        world.set_block(IVec3::new(0, 1, 2), Block::Air);
        snapshot.world = SessionWorld::Demo(world);
        assert!((camera.view(&snapshot, 1.0, 0.0, 0.0).eye.z - 4.5).abs() < 1.0e-6);
        camera.perspective = Perspective::Front;
        assert!((camera.view(&snapshot, 1.0, 0.0, 0.0).eye.z + 3.5).abs() < 1.0e-6);
        snapshot.world = SessionWorld::Loaded(std::sync::Arc::new(
            native_world::loaded::World::new("minecraft:overworld"),
        ));
        camera.perspective = Perspective::Back;
        assert_eq!(
            camera.view(&snapshot, 1.0, 0.0, 0.0).eye,
            snapshot.camera.eye(1.0)
        );
    }

    #[test]
    #[ignore = "requires installed Minecraft 26.3 and Java 25"]
    fn zoom_and_visual_shapes_match_java_camera() {
        use native_world::loaded::BlockState;
        use serde_json::json;
        let variants: &[(&str, &[(&str, &str)])] = &[
            ("stone", &[]),
            ("glass", &[]),
            ("red_stained_glass", &[]),
            ("tinted_glass", &[]),
            ("powder_snow", &[]),
            ("mud", &[]),
            ("soul_sand", &[]),
            ("snow", &[("layers", "1")]),
            ("snow", &[("layers", "4")]),
            ("snow", &[("layers", "8")]),
            ("oak_slab", &[("type", "bottom"), ("waterlogged", "false")]),
            (
                "oak_fence",
                &[
                    ("north", "true"),
                    ("east", "false"),
                    ("south", "false"),
                    ("west", "true"),
                    ("waterlogged", "false"),
                ],
            ),
            (
                "iron_bars",
                &[
                    ("north", "true"),
                    ("east", "false"),
                    ("south", "false"),
                    ("west", "true"),
                    ("waterlogged", "false"),
                ],
            ),
        ];
        let mut scenarios = Vec::new();
        let mut input = Vec::new();
        for &(name, properties) in variants {
            let state = BlockState {
                name: format!("minecraft:{name}"),
                properties: properties
                    .iter()
                    .map(|(k, v)| ((*k).into(), (*v).into()))
                    .collect(),
            };
            assert!(
                block_visual_shape(&state).is_some(),
                "unsupported test state {state:?}"
            );
            for x in [0.15, 0.5, 0.85] {
                for y in [1.05, 1.45, 1.95] {
                    for direction in [
                        Vec3::NEG_Z,
                        Vec3::new(0.2, 0.1, -1.0).normalize(),
                        Vec3::new(-0.3, -0.2, -1.0).normalize(),
                    ] {
                        let eye = DVec3::new(x, y, 0.5);
                        let blocks = [
                            (IVec3::new(0, 1, 2), state.clone()),
                            (IVec3::new(0, 0, 3), state.clone()),
                        ];
                        let json_blocks: Vec<_> = blocks.iter().map(|(pos, state)| json!({"position":pos.to_array(), "name":state.name, "properties":state.properties})).collect();
                        input.push(json!({"eye":eye.to_array(), "direction":direction.to_array(), "blocks":json_blocks}));
                        scenarios.push((eye, direction, blocks));
                    }
                }
            }
        }
        let expected: Vec<f32> = serde_json::from_value(run_java_oracle(
            "ThirdPersonCameraOracle",
            include_str!("../tests/java/ThirdPersonCameraOracle.java"),
            &input,
        ))
        .unwrap();
        assert_eq!(scenarios.len(), expected.len());
        for (index, ((eye, direction, blocks), expected)) in
            scenarios.into_iter().zip(expected).enumerate()
        {
            let actual = max_zoom(eye, direction, 4.0, |from, to| {
                clip_segment(from, to, |cell| {
                    let shape = blocks
                        .iter()
                        .find(|(pos, _)| *pos == cell)
                        .map_or_else(Vec::new, |(_, state)| block_visual_shape(state).unwrap());
                    Ok::<_, ()>(clip_shape(&shape, cell, from, to))
                })
                .map(|hit| hit.map(|hit| hit.location))
            })
            .unwrap();
            assert!(
                (actual - expected).abs() < 1.0e-5,
                "case {index}, actual {actual}, Java {expected}"
            );
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft 26.3 and Java 25"]
    fn player_model_positions_match_java_humanoid_model() {
        use serde_json::json;
        let mut input = Vec::new();
        let mut rust = Vec::new();
        for slim in [false, true] {
            for crouch in [false, true] {
                for yaw in [0.0_f32, 0.8] {
                    for pitch in [0.0_f32, 0.3] {
                        for (walk, speed) in [(0.0_f32, 0.0_f32), (2.3, 0.6)] {
                            for age in [0.0_f32, 14.0] {
                                input.push(json!({"slim":slim,"crouch":crouch,"yaw":yaw,"pitch":pitch,"walk":walk,"speed":speed,"age":age}));
                                rust.push(
                                    crate::player_preview::world_player(
                                        slim,
                                        Vec3::ZERO,
                                        yaw,
                                        pitch,
                                        walk,
                                        speed,
                                        age,
                                        crouch,
                                        false,
                                        u32::MAX,
                                    )
                                    .0,
                                );
                            }
                        }
                    }
                }
            }
        }
        let java: Vec<Vec<[f32; 3]>> = serde_json::from_value(run_java_oracle(
            "ThirdPersonPlayerOracle",
            include_str!("../tests/java/ThirdPersonPlayerOracle.java"),
            &input,
        ))
        .unwrap();
        assert_eq!(java.len(), rust.len());
        for (case, (expected, actual)) in java.iter().zip(&rust).enumerate() {
            assert_eq!(expected.len(), actual.len(), "case {case}");
            for (index, (expected, actual)) in expected.iter().zip(actual).enumerate() {
                let delta = Vec3::from_array(*expected) - Vec3::from_array(actual.position);
                assert!(
                    delta.length() < 0.000_04,
                    "case {case}, vertex {index}: Java {expected:?}, Rust {:?}, input {}",
                    actual.position,
                    input[case]
                );
            }
        }
    }
}
