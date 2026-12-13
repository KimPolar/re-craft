use anyhow::{Context, Result, bail, ensure};
use native_session::{
    accessible_chunk::{
        GenerationFuture, GenerationFutureId, GenerationFutureResult, accessible_dependencies,
    },
    chunk_visibility::{
        FullChunkStatus, FullStatusConfirmation, FutureObservation, HolderStatus,
        HolderStatusCallbacks, StatusConfirmation,
    },
    ticking_preparation::{
        AccessibleConfirmationLinks, AccessibleRequestId, TickingExecutorEvent, TickingPreparations,
    },
};
use native_world::loaded::ChunkPos;

struct Bridge {
    queue: TickingPreparations,
    links: AccessibleConfirmationLinks,
    center: ChunkPos,
    sources: [GenerationFuture; 9],
    current: Option<AccessibleRequestId>,
    next_request: u64,
    token: Option<StatusConfirmation>,
    queue_logged: bool,
    events: Vec<String>,
}

fn name(status: FullChunkStatus) -> &'static str {
    match status {
        FullChunkStatus::Inaccessible => "INACCESSIBLE",
        FullChunkStatus::Full => "FULL",
        FullChunkStatus::BlockTicking => "BLOCK_TICKING",
        FullChunkStatus::EntityTicking => "ENTITY_TICKING",
    }
}

impl Bridge {
    fn new() -> Result<Self> {
        let queue = TickingPreparations::with_entity_tracking();
        let links = AccessibleConfirmationLinks::new(&queue)?;
        Ok(Self {
            queue,
            links,
            center: ChunkPos { x: 0, z: 0 },
            sources: std::array::from_fn(|index| GenerationFuture {
                id: GenerationFutureId(index as u64 + 1),
                result: None,
            }),
            current: None,
            next_request: 0,
            token: None,
            queue_logged: false,
            events: Vec::new(),
        })
    }

    fn log_queue(&mut self) {
        if !self.queue_logged && self.queue.peek_executor_event().is_some() {
            self.queue_logged = true;
            self.events.push("queued".into());
        }
    }

    fn finish_source(&mut self, index: usize, result: GenerationFutureResult) -> Result<()> {
        if self.sources[index].result.is_some() {
            return Ok(());
        }
        self.sources[index].result = Some(result);
        if self.current.is_some() {
            self.queue
                .complete_generation(self.sources[index].id, result)?;
        }
        self.log_queue();
        Ok(())
    }

    fn finish_neighbors(&mut self) -> Result<()> {
        for index in 0..9 {
            if index != 4 {
                self.finish_source(index, GenerationFutureResult::ProtoChunk)?;
            }
        }
        Ok(())
    }

    fn finish_center(&mut self) -> Result<()> {
        self.events.push("complete".into());
        self.finish_source(4, GenerationFutureResult::LevelChunk)
    }

    fn level(&mut self, holder: &mut HolderStatus, level: i32) -> Result<()> {
        holder.update(level, self)?;
        self.log_queue();
        Ok(())
    }

    fn drain(&mut self, holder: &mut HolderStatus) -> Result<()> {
        while let Some(event) = self.queue.next_executor_event() {
            let TickingExecutorEvent::AccessibleStatus(listener) = event else {
                bail!("unexpected event in accessible status test");
            };
            self.events.push("run".into());
            let notification = self.links.take_queued(&self.queue, listener)?;
            ensure!(
                notification.position() == self.center,
                "wrong holder position"
            );
            notification.acknowledge(holder)?;
            self.notify_immediately(notification.status())?;
        }
        Ok(())
    }
}

impl HolderStatusCallbacks for Bridge {
    type Future = AccessibleRequestId;

    fn prepare_future(&mut self, status: FullChunkStatus) -> Result<Self::Future> {
        ensure!(
            status == FullChunkStatus::Full,
            "unexpected holder promotion"
        );
        let id = AccessibleRequestId(self.next_request);
        self.next_request += 1;
        let positions = accessible_dependencies(self.center);
        let sources = self.sources;
        self.queue.start_accessible(id, self.center, |pos, stage| {
            let index = positions
                .iter()
                .position(|&(candidate, _)| candidate == pos)
                .unwrap();
            assert_eq!(positions[index].1, stage);
            Some(sources[index])
        })?;
        self.current = Some(id);
        Ok(id)
    }

    fn subscribe(
        &mut self,
        future: Self::Future,
        confirmation: StatusConfirmation,
    ) -> Result<FutureObservation> {
        self.token = Some(confirmation.clone());
        self.links.subscribe(
            &mut self.queue,
            future,
            self.center,
            FullStatusConfirmation::try_from(confirmation)?,
        )
    }

    fn cancel_confirmation(
        &mut self,
        status: FullChunkStatus,
        confirmation: &StatusConfirmation,
    ) -> Result<()> {
        ensure!(
            status == FullChunkStatus::Full,
            "unexpected confirmation cancellation"
        );
        self.links.cancel(&mut self.queue, confirmation)?;
        Ok(())
    }

    fn demote_future(&mut self, status: FullChunkStatus) -> Result<()> {
        ensure!(
            status == FullChunkStatus::Full,
            "unexpected holder demotion"
        );
        self.queue
            .cancel_accessible(self.current.context("accessible future missing")?)?;
        Ok(())
    }

    fn enqueue_notification(&mut self, _: FullChunkStatus) -> Result<()> {
        bail!("accessible confirmation queued through the wrong path")
    }

    fn notify_immediately(&mut self, status: FullChunkStatus) -> Result<()> {
        self.events.push(format!("status:{}", name(status)));
        Ok(())
    }
}

fn traces() -> Result<Vec<(&'static str, String)>> {
    let mut output = Vec::new();
    let mut holder = HolderStatus::default();
    let mut bridge = Bridge::new()?;
    bridge.level(&mut holder, 33)?;
    bridge.finish_neighbors()?;
    bridge.finish_center()?;
    bridge.level(&mut holder, 34)?;
    bridge.drain(&mut holder)?;
    output.push(("late", bridge.events.join(",")));
    assert_eq!(bridge.links.pending_len(), 0);

    let mut holder = HolderStatus::default();
    let mut bridge = Bridge::new()?;
    bridge.level(&mut holder, 33)?;
    bridge.level(&mut holder, 34)?;
    bridge.finish_neighbors()?;
    bridge.finish_center()?;
    bridge.drain(&mut holder)?;
    output.push(("cancelled", bridge.events.join(",")));
    assert_eq!(bridge.links.pending_len(), 0);

    let mut holder = HolderStatus::default();
    let mut bridge = Bridge::new()?;
    bridge.level(&mut holder, 33)?;
    bridge.finish_neighbors()?;
    bridge.finish_center()?;
    bridge.drain(&mut holder)?;
    bridge.level(&mut holder, 34)?;
    bridge.drain(&mut holder)?;
    output.push(("current", bridge.events.join(",")));

    let mut holder = HolderStatus::default();
    let mut bridge = Bridge::new()?;
    bridge.finish_neighbors()?;
    bridge.finish_center()?;
    bridge.level(&mut holder, 33)?;
    bridge.level(&mut holder, 34)?;
    bridge.drain(&mut holder)?;
    output.push(("ready", bridge.events.join(",")));

    let mut holder = HolderStatus::default();
    let mut bridge = Bridge::new()?;
    bridge.level(&mut holder, 33)?;
    bridge.finish_source(0, GenerationFutureResult::Unavailable)?;
    bridge.finish_neighbors()?;
    bridge.finish_center()?;
    bridge.level(&mut holder, 34)?;
    bridge.drain(&mut holder)?;
    output.push(("failed", bridge.events.join(",")));
    assert_eq!(bridge.links.pending_len(), 0);

    let mut holder = HolderStatus::default();
    let mut bridge = Bridge::new()?;
    bridge.level(&mut holder, 33)?;
    bridge.level(&mut holder, 34)?;
    bridge.finish_neighbors()?;
    bridge.finish_center()?;
    bridge.level(&mut holder, 33)?;
    bridge.drain(&mut holder)?;
    output.push(("reentry", bridge.events.join(",")));
    assert_eq!(bridge.links.pending_len(), 0);
    Ok(output)
}

#[test]
fn accessible_confirmations_survive_only_queued_promotions() -> Result<()> {
    let output = traces()?;
    assert!(output.iter().any(|(name, events)| *name == "late"
        && events == "complete,queued,status:INACCESSIBLE,run,status:FULL"));
    assert!(
        output
            .iter()
            .any(|(name, events)| *name == "cancelled" && events == "status:INACCESSIBLE,complete")
    );

    let mut holder = HolderStatus::default();
    let mut bridge = Bridge::new()?;
    bridge.level(&mut holder, 33)?;
    let token = bridge.token.clone().unwrap();
    let mut foreign_queue = TickingPreparations::with_entity_tracking();
    assert!(bridge.links.cancel(&mut foreign_queue, &token).is_err());
    bridge.finish_neighbors()?;
    bridge.finish_center()?;
    let Some(TickingExecutorEvent::AccessibleStatus(listener)) = bridge.queue.peek_executor_event()
    else {
        bail!("expected queued status callback");
    };
    assert!(bridge.links.take_queued(&bridge.queue, listener).is_err());
    bridge.level(&mut holder, 34)?;
    assert!(bridge.queue.retire_accessible(bridge.current.unwrap())?);
    assert_eq!(
        bridge.queue.next_executor_event(),
        Some(TickingExecutorEvent::AccessibleStatus(listener))
    );
    let notification = bridge.links.take_queued(&bridge.queue, listener)?;
    assert!(!notification.acknowledge(&mut HolderStatus::default())?);
    assert_eq!(notification.status(), FullChunkStatus::Full);
    assert_eq!(bridge.links.pending_len(), 0);

    let mut first_holder = HolderStatus::default();
    let mut second_holder = HolderStatus::default();
    let mut first_bridge = Bridge::new()?;
    let mut second_bridge = Bridge::new()?;
    first_bridge.level(&mut first_holder, 33)?;
    second_bridge.level(&mut second_holder, 33)?;
    let first = first_bridge.token.unwrap();
    let second = second_bridge.token.unwrap();
    let mut confirmations = std::collections::HashSet::new();
    assert!(confirmations.insert(first.clone()));
    assert!(confirmations.insert(second));
    assert!(!confirmations.insert(first));
    Ok(())
}

#[test]
fn accessible_links_only_accept_full_status_confirmations() -> Result<()> {
    #[derive(Default)]
    struct Capture {
        token: Option<StatusConfirmation>,
    }
    impl HolderStatusCallbacks for Capture {
        type Future = FullChunkStatus;

        fn prepare_future(&mut self, status: FullChunkStatus) -> Result<Self::Future> {
            Ok(status)
        }
        fn subscribe(
            &mut self,
            _: Self::Future,
            token: StatusConfirmation,
        ) -> Result<FutureObservation> {
            self.token = Some(token);
            Ok(FutureObservation::Pending)
        }
        fn cancel_confirmation(
            &mut self,
            _: FullChunkStatus,
            _: &StatusConfirmation,
        ) -> Result<()> {
            Ok(())
        }
        fn demote_future(&mut self, _: FullChunkStatus) -> Result<()> {
            Ok(())
        }
        fn enqueue_notification(&mut self, _: FullChunkStatus) -> Result<()> {
            Ok(())
        }
        fn notify_immediately(&mut self, _: FullChunkStatus) -> Result<()> {
            Ok(())
        }
    }

    for (level, expected) in [
        (33, FullChunkStatus::Full),
        (32, FullChunkStatus::BlockTicking),
        (31, FullChunkStatus::EntityTicking),
    ] {
        let mut holder = HolderStatus::default();
        let mut callbacks = Capture::default();
        holder.update(level, &mut callbacks)?;
        let token = callbacks.token.context("confirmation was not subscribed")?;
        assert_eq!(token.status(), expected);
        assert_eq!(
            FullStatusConfirmation::try_from(token).is_ok(),
            expected == FullChunkStatus::Full
        );
    }
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn accessible_status_notifications_match_real_java_holder() -> Result<()> {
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
    let source = temp.path().join("AccessibleStatusBridgeOracle.java");
    std::fs::write(
        &source,
        include_str!("java/AccessibleStatusBridgeOracle.java"),
    )?;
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
        .arg("AccessibleStatusBridgeOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "Java oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8(output.stdout)?;
    let actual: Vec<_> = output
        .lines()
        .filter_map(|line| {
            let row = line.strip_prefix("B ")?;
            Some(row.split_once(' ').unwrap_or((row, "")))
        })
        .collect();
    let expected = traces()?;
    assert_eq!(actual.len(), expected.len());
    for ((actual_name, actual_events), (name, events)) in actual.iter().zip(expected) {
        assert_eq!((*actual_name, *actual_events), (name, events.as_str()));
    }
    Ok(())
}
