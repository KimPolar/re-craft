use anyhow::Result;
use native_session::{
    accessible_chunk::{
        AccessibleChunk, AccessibleState, GenerationFuture, GenerationFutureId,
        GenerationFutureResult, accessible_dependencies,
    },
    worldgen::schedule::GenerationStage,
};
use native_world::loaded::ChunkPos;

fn label(state: AccessibleState) -> &'static str {
    match state {
        AccessibleState::Waiting => "waiting",
        AccessibleState::Available => "available",
        AccessibleState::Unavailable => "unavailable",
        AccessibleState::Exceptional => "exception",
    }
}

fn trace(name: &str, missing: Option<usize>) -> Result<String> {
    use GenerationFutureResult::{Exceptional, LevelChunk, OtherChunk, Unavailable};
    let center = ChunkPos { x: 0, z: 0 };
    let dependencies = accessible_dependencies(center);
    let mut requests = Vec::new();
    let id = |index: usize| {
        GenerationFutureId(if name == "shared" && index == 7 {
            1
        } else {
            index as u64
        })
    };
    let mut future = AccessibleChunk::start(center, |pos, stage| {
        let index = dependencies.iter().position(|&(p, _)| p == pos).unwrap();
        if missing == Some(index) {
            return None;
        }
        requests.push(format!("{},{}:{}", pos.x, pos.z, stage.id()));
        Some(GenerationFuture {
            id: id(index),
            result: (name == "ready").then_some(LevelChunk),
        })
    })?;
    let initial = future.state();
    if missing.is_none() && name != "ready" {
        for index in 0..8 {
            let result = match (name, index) {
                ("unavailable", 2) => Unavailable,
                ("exception", 2) => Exceptional,
                ("bad-center", 4) | ("neighbor-proto", 2) => OtherChunk,
                _ => LevelChunk,
            };
            future.complete(id(index), result)?;
        }
    }
    if name == "cancel" {
        assert!(future.cancel());
    }
    let before_last = future.state();
    if missing.is_none() && name != "ready" {
        future.complete(id(8), LevelChunk)?;
    }
    Ok(format!(
        "{name}|{}|{}|{}|{}",
        requests.join(";"),
        label(initial),
        label(before_last),
        label(future.state())
    ))
}

fn traces() -> Result<Vec<String>> {
    let mut result = Vec::new();
    for index in 0..9 {
        result.push(trace(&format!("missing{index}"), Some(index))?);
    }
    for name in [
        "ready",
        "success",
        "unavailable",
        "exception",
        "bad-center",
        "neighbor-proto",
        "cancel",
        "shared",
    ] {
        result.push(trace(name, None)?);
    }
    Ok(result)
}

#[test]
fn accessible_requests_keep_real_stage_and_future_identity() -> Result<()> {
    let center = ChunkPos {
        x: i32::MIN,
        z: i32::MAX,
    };
    let dependencies = accessible_dependencies(center);
    assert_eq!(
        dependencies[0],
        (
            ChunkPos {
                x: i32::MAX,
                z: i32::MAX - 1
            },
            GenerationStage::InitializeLight
        )
    );
    assert_eq!(dependencies[4], (center, GenerationStage::Full));
    assert_eq!(
        dependencies[8],
        (
            ChunkPos {
                x: i32::MIN + 1,
                z: i32::MIN
            },
            GenerationStage::InitializeLight
        )
    );

    let rows = traces()?;
    assert_eq!(rows.len(), 17);
    assert!(
        rows.iter()
            .find(|row| row.starts_with("success|"))
            .unwrap()
            .ends_with("|waiting|waiting|available")
    );
    assert!(
        rows.iter()
            .find(|row| row.starts_with("exception|"))
            .unwrap()
            .ends_with("|waiting|waiting|exception")
    );
    assert!(
        rows.iter()
            .find(|row| row.starts_with("bad-center|"))
            .unwrap()
            .ends_with("|waiting|waiting|exception")
    );
    assert!(
        rows.iter()
            .find(|row| row.starts_with("neighbor-proto|"))
            .unwrap()
            .ends_with("|waiting|waiting|available")
    );

    let mut future = AccessibleChunk::start(ChunkPos { x: 0, z: 0 }, |_, _| {
        Some(GenerationFuture {
            id: GenerationFutureId(1),
            result: None,
        })
    })?;
    assert!(
        future
            .complete(GenerationFutureId(99), GenerationFutureResult::LevelChunk)
            .is_err()
    );
    assert_eq!(future.state(), AccessibleState::Waiting);
    assert!(future.complete(GenerationFutureId(1), GenerationFutureResult::LevelChunk)?);
    assert_eq!(future.state(), AccessibleState::Available);
    assert!(!future.cancel());

    let mut requests = 0;
    assert!(
        AccessibleChunk::start(ChunkPos { x: 0, z: 0 }, |_, _| {
            requests += 1;
            Some(GenerationFuture {
                id: GenerationFutureId(2),
                result: Some(if requests == 1 {
                    GenerationFutureResult::LevelChunk
                } else {
                    GenerationFutureResult::OtherChunk
                }),
            })
        })
        .is_err()
    );

    let mut future = AccessibleChunk::start(ChunkPos { x: 0, z: 0 }, |_, _| {
        Some(GenerationFuture {
            id: GenerationFutureId(3),
            result: None,
        })
    })?;
    assert!(future.complete_exceptionally());
    assert!(!future.complete(GenerationFutureId(3), GenerationFutureResult::LevelChunk)?);
    assert_eq!(future.state(), AccessibleState::Exceptional);
    Ok(())
}

#[test]
fn accessible_completion_drives_the_holder_confirmation() -> Result<()> {
    use native_session::chunk_visibility::{
        FullChunkStatus, FutureCompletion, FutureObservation, HolderStatus, HolderStatusCallbacks,
        StatusConfirmation,
    };

    struct Callbacks {
        accessible: AccessibleChunk,
        token: Option<StatusConfirmation>,
        events: Vec<FullChunkStatus>,
        queued: Vec<FullChunkStatus>,
    }
    impl HolderStatusCallbacks for Callbacks {
        type Future = ();

        fn prepare_future(&mut self, status: FullChunkStatus) -> Result<()> {
            assert_eq!(status, FullChunkStatus::Full);
            Ok(())
        }
        fn subscribe(&mut self, _: (), token: StatusConfirmation) -> Result<FutureObservation> {
            self.token = Some(token);
            Ok(self.accessible.observation())
        }
        fn cancel_confirmation(
            &mut self,
            _: FullChunkStatus,
            token: &StatusConfirmation,
        ) -> Result<()> {
            assert!(
                self.token
                    .as_ref()
                    .is_some_and(|current| current.same_confirmation(token))
            );
            self.token = None;
            Ok(())
        }
        fn demote_future(&mut self, status: FullChunkStatus) -> Result<()> {
            assert_eq!(status, FullChunkStatus::Full);
            self.accessible.cancel();
            Ok(())
        }
        fn enqueue_notification(&mut self, status: FullChunkStatus) -> Result<()> {
            self.queued.push(status);
            Ok(())
        }
        fn notify_immediately(&mut self, status: FullChunkStatus) -> Result<()> {
            self.events.push(status);
            Ok(())
        }
    }

    let positions = accessible_dependencies(ChunkPos { x: 0, z: 0 });
    let accessible = AccessibleChunk::start(ChunkPos { x: 0, z: 0 }, |pos, _| {
        Some(GenerationFuture {
            id: GenerationFutureId(positions.iter().position(|&(p, _)| p == pos).unwrap() as u64),
            result: None,
        })
    })?;
    let mut callbacks = Callbacks {
        accessible,
        token: None,
        events: Vec::new(),
        queued: Vec::new(),
    };
    let mut holder = HolderStatus::default();
    holder.update(33, &mut callbacks)?;
    for index in 0..8 {
        callbacks.accessible.complete(
            GenerationFutureId(index),
            if index == 4 {
                GenerationFutureResult::LevelChunk
            } else {
                GenerationFutureResult::OtherChunk
            },
        )?;
    }
    assert_eq!(
        callbacks.accessible.observation(),
        FutureObservation::Pending
    );
    assert!(callbacks.queued.is_empty());
    callbacks
        .accessible
        .complete(GenerationFutureId(8), GenerationFutureResult::OtherChunk)?;
    let FutureObservation::Completed(completion) = callbacks.accessible.observation() else {
        panic!("accessible future should have completed");
    };
    assert_eq!(completion, FutureCompletion::Available);
    let token = callbacks.token.take().unwrap();
    assert!(holder.complete(&token, completion, &mut callbacks)?);
    holder.update(34, &mut callbacks)?;
    assert_eq!(callbacks.events, [FullChunkStatus::Inaccessible]);
    assert_eq!(callbacks.queued, [FullChunkStatus::Full]);
    Ok(())
}

#[test]
fn accessible_future_uses_real_holder_stage_completions() -> Result<()> {
    use native_session::full_generation::{FullFutureIds, FullGenerationHolder};
    use std::collections::BTreeMap;

    let center = ChunkPos { x: 7, z: -4 };
    for cancel_neighbor in [false, true] {
        let mut ids = FullFutureIds::default();
        let mut entries = Vec::new();
        let mut observed = BTreeMap::new();
        for (position, stage) in accessible_dependencies(center) {
            let mut holder = FullGenerationHolder::default();
            holder.update_highest_allowed_status(
                if stage == GenerationStage::Full {
                    33
                } else {
                    34
                },
                |_| unreachable!(),
            );
            let owner = holder.owner();
            let future = holder.request_stage(stage, &mut ids)?;
            if stage == GenerationStage::Full {
                assert_eq!(holder.request_full(&mut ids)?.id.0, future.id.0);
            }
            observed.insert(position, (stage, future));
            entries.push((holder, owner, stage, future));
        }
        let mut accessible = AccessibleChunk::start(center, |position, stage| {
            let &(actual_stage, future) = observed.get(&position)?;
            assert_eq!(stage, actual_stage);
            Some(future)
        })?;
        for (index, (holder, owner, stage, future)) in entries.iter_mut().enumerate() {
            let event = if cancel_neighbor && index == 0 {
                let mut cancelled = None;
                holder.update_highest_allowed_status(35, |event| cancelled = Some(event));
                cancelled.unwrap()
            } else {
                holder
                    .complete_stage(
                        owner,
                        &mut ids,
                        *stage,
                        if *stage == GenerationStage::Full {
                            GenerationFutureResult::LevelChunk
                        } else {
                            GenerationFutureResult::ProtoChunk
                        },
                    )?
                    .unwrap()
            };
            assert_eq!(event.id, future.id);
            assert!(accessible.complete(event.id, event.result)?);
            if index < 8 {
                assert_eq!(accessible.state(), AccessibleState::Waiting);
            }
        }
        assert_eq!(
            accessible.state(),
            if cancel_neighbor {
                AccessibleState::Unavailable
            } else {
                AccessibleState::Available
            }
        );
    }
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn accessible_dependencies_and_completion_match_java() -> Result<()> {
    use anyhow::{Context, ensure};
    use std::{path::PathBuf, process::Command};
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "unexpected Minecraft version");
    let _resources = native_resources::packs::ResourceStack::open(&game)?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
        .join("bin");
    let temp = tempfile::tempdir()?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"]
        .as_array()
        .context("libraries missing")?
    {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths)?;
    let source = temp.path().join("AccessibleChunkOracle.java");
    std::fs::write(&source, include_str!("java/AccessibleChunkOracle.java"))?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java oracle compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(classpath)
        .arg("AccessibleChunkOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "Java oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8(output.stdout)?;
    let actual: Vec<_> = output
        .lines()
        .filter_map(|line| line.strip_prefix("A "))
        .collect();
    let expected = traces()?;
    assert_eq!(actual, expected);
    Ok(())
}
