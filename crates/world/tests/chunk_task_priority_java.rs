//! Compare the shared priority queue against the installed Java 26.3 queue.

#![cfg(target_os = "windows")]

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    process::Command,
};

use native_core::chunk_task_queue::ChunkTaskPriorityQueue;
use native_world::{
    generation_light::{
        DispatchedLightTask, LightDispatchStep, LightPriority, LightPriorityLevels, LightQueueTask,
        LightTaskDispatcher,
    },
    loaded::ChunkPos,
};

fn ids(tasks: &[u32]) -> String {
    tasks
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn run_java(class: &str, source_text: &str, script: &[String]) -> String {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("APPDATA").unwrap()).join(".minecraft"));
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
            .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
        .join("bin");
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
    let temp = tempfile::tempdir().unwrap();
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
    let output = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(source)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let input = temp.path().join("operations.txt");
    std::fs::write(&input, script.join("\n")).unwrap();
    let output = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(classpath)
        .arg(class)
        .arg(input)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn chunk_task_priority_queue_matches_java_26_3() {
    let mut script = vec![
        "S 0 2 1".to_string(),
        "S 1 2 2".to_string(),
        "S 0 2 3".to_string(),
        "S 0 1 4".to_string(),
        "R 0 2 1".to_string(),
        "I".to_string(),
        "R 0 1 1".to_string(),
        "C 1 0".to_string(),
        "P".to_string(),
    ];
    let mut random = 0x3a41_2ef9_c675_987bu64;
    let mut next = || {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random
    };
    for id in 5..=8_004 {
        let x = ((next() % 17) as i32) - 8;
        let z = ((next() % 17) as i32) - 8;
        let key = u64::from(x as u32) | (u64::from(z as u32) << 32);
        let level = (next() % 8) as usize;
        let line = match next() % 100 {
            0..=44 => format!("S {key} {level} {id}"),
            45..=66 => {
                let old = if next() % 13 == 0 { 10_000 } else { level };
                format!("R {key} {old} {}", next() % 8)
            }
            67..=77 => format!("C {key} {}", next() % 2),
            _ => "P".to_string(),
        };
        script.push(line);
        if id % 113 == 0 {
            script.push("I".to_string());
        }
    }
    // Drain more often than the maximum number of distinct queued batches.
    script.extend((0..2_500).map(|_| "P".to_string()));
    script.push("I".to_string());

    let mut queue = ChunkTaskPriorityQueue::new(64);
    let mut expected = Vec::new();
    for line in &script {
        let words: Vec<_> = line.split(' ').collect();
        let key = || words[1].parse::<u64>().unwrap();
        match words[0] {
            "S" => queue
                .submit(key(), words[2].parse().unwrap(), words[3].parse().unwrap())
                .unwrap(),
            "R" => queue
                .resort(key(), words[2].parse().unwrap(), words[3].parse().unwrap())
                .unwrap(),
            "C" => queue.release(key(), words[2] == "1"),
            "P" => match queue.pop() {
                Some(batch) => expected.push(format!(
                    "TRACE|P|{}|{}|{}",
                    batch.priority,
                    batch.key,
                    ids(&batch.tasks)
                )),
                None => expected.push("TRACE|P|-".to_string()),
            },
            "I" => {
                let rows = queue
                    .iter()
                    .map(|(priority, key, tasks)| format!("{priority}:{key}:{}", ids(tasks)))
                    .collect::<Vec<_>>()
                    .join(";");
                expected.push(format!("TRACE|I|{rows}"));
            }
            _ => unreachable!(),
        }
    }
    let stdout = run_java(
        "ChunkTaskPriorityOracle",
        include_str!("java/ChunkTaskPriorityOracle.java"),
        &script,
    );
    let observed: Vec<_> = stdout
        .lines()
        .filter(|line| line.starts_with("TRACE|"))
        .collect();
    assert_eq!(observed.len(), expected.len());
    for (index, (actual, expected)) in observed.iter().zip(&expected).enumerate() {
        assert_eq!(actual, expected, "queue observation {index}");
    }
}

struct Levels(HashMap<u64, usize>);

impl LightPriorityLevels for Levels {
    fn get(&mut self, handle: u64) -> Option<usize> {
        self.0.get(&handle).copied()
    }
    fn set(&mut self, handle: u64, level: usize) -> Option<()> {
        *self.0.get_mut(&handle)? = level;
        Some(())
    }
}

fn chunk(key: u64) -> ChunkPos {
    ChunkPos {
        x: key as u32 as i32,
        z: (key >> 32) as u32 as i32,
    }
}

fn run_worker(
    task: DispatchedLightTask,
    dispatcher: &mut LightTaskDispatcher,
    events: &mut Vec<String>,
) {
    let LightQueueTask::PostNotify { completion } = task.task else {
        panic!("unexpected task");
    };
    events.push(format!("T{completion}"));
    dispatcher.complete(task.receipt).unwrap();
}

#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn light_dispatcher_matches_java_with_independently_stepped_executors() {
    let keys: Vec<_> = (-2i32..=2)
        .flat_map(|x| (-2i32..=2).map(move |z| u64::from(x as u32) | (u64::from(z as u32) << 32)))
        .collect();
    let mut script: Vec<String> = keys.iter().map(|key| format!("L {key} 4")).collect();
    // Multiple tasks for the same chunk, interleaved with a fixed-priority
    // task and a priority change before the dispatcher has run.
    script.extend(
        [
            "S 0 dynamic 1",
            "S 0 dynamic 2",
            "S 1 0 3",
            "R 0 2",
            "A 3",
            "D",
            "D",
            "D",
            "D",
            "D",
            "W",
            "D",
            "W",
            "I",
        ]
        .map(str::to_string),
    );
    let mut random = 0x71e4_cd8b_5af2_3c09u64;
    let mut next = || {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random
    };
    for id in 4..=3_003 {
        let key = keys[next() as usize % keys.len()];
        let operation = next() % 100;
        script.push(match operation {
            0..=27 => format!(
                "S {key} {} {id}",
                if next() % 2 == 0 {
                    "dynamic".to_string()
                } else {
                    (next() % 8).to_string()
                }
            ),
            28..=37 => format!("R {key} {}", next() % 8),
            38..=47 => format!("C {key} {} {id}", next() % 2),
            48..=74 => "D".to_string(),
            75..=87 => "W".to_string(),
            88..=91 => format!("L {key} {}", next() % 8),
            92..=95 => format!("A {}", next() % 4),
            _ => "I".to_string(),
        });
    }
    for _ in 0..3_000 {
        script.push("D".to_string());
        script.push("W".to_string());
    }
    script.push("I".to_string());

    let mut levels = Levels(HashMap::new());
    let mut dispatcher = LightTaskDispatcher::new(64);
    let mut worker = VecDeque::new();
    let mut events = Vec::new();
    let mut expected = Vec::new();
    let mut inline_next = 0usize;
    for line in &script {
        let words: Vec<_> = line.split(' ').collect();
        let key = || words[1].parse::<u64>().unwrap();
        match words[0] {
            "A" => inline_next = words[1].parse().unwrap(),
            "L" => {
                levels.0.insert(key(), words[2].parse().unwrap());
            }
            "S" => {
                let priority = if words[2] == "dynamic" {
                    LightPriority::Supplied(key())
                } else {
                    LightPriority::Fixed(words[2].parse().unwrap())
                };
                dispatcher
                    .submit(
                        chunk(key()),
                        priority,
                        LightQueueTask::PostNotify {
                            completion: words[3].parse().unwrap(),
                        },
                    )
                    .unwrap();
            }
            "R" => dispatcher
                .reprioritize(chunk(key()), key(), words[2].parse().unwrap())
                .unwrap(),
            "C" => dispatcher
                .release(chunk(key()), words[2] == "1", words[3].parse().unwrap())
                .unwrap(),
            "D" => {
                let step = dispatcher.step(&mut levels).unwrap();
                expected.push(format!("TRACE|D|{}", step.is_some()));
                match step {
                    Some(LightDispatchStep::Released { completion }) => {
                        events.push(format!("C{completion}"))
                    }
                    Some(LightDispatchStep::Dispatched {
                        tasks, schedule, ..
                    }) => {
                        for task in tasks {
                            if inline_next > 0 && worker.is_empty() {
                                inline_next -= 1;
                                run_worker(task, &mut dispatcher, &mut events);
                            } else {
                                worker.push_back(task);
                            }
                        }
                        dispatcher.finish_scheduling(schedule).unwrap();
                    }
                    _ => {}
                }
            }
            "W" => {
                let task = worker.pop_front();
                expected.push(format!("TRACE|W|{}", task.is_some()));
                if let Some(task) = task {
                    run_worker(task, &mut dispatcher, &mut events);
                }
            }
            "I" => {
                expected.push(format!(
                    "TRACE|I|{}|{}|{}",
                    worker.len(),
                    dispatcher.has_work().unwrap(),
                    events.join(",")
                ));
                events.clear();
            }
            _ => unreachable!(),
        }
    }
    assert!(expected.iter().any(|line| line.ends_with("|T3,T1,T2")));
    let stdout = run_java(
        "LightTaskDispatcherOracle",
        include_str!("java/LightTaskDispatcherOracle.java"),
        &script,
    );
    let observed: Vec<_> = stdout
        .lines()
        .filter(|line| line.starts_with("TRACE|"))
        .collect();
    assert_eq!(observed.len(), expected.len());
    for (index, (actual, expected)) in observed.iter().zip(&expected).enumerate() {
        assert_eq!(actual, expected, "dispatcher observation {index}");
    }
}
