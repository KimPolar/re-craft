//! Compare four-block climate volume sampling, including interpolation, to Java.
use native_resources::{
    density::{DensityCompiler, DensityEvaluator, WorldgenRandom},
    noise_router::{NoiseRouter, RouterField},
    packs::{ResourceProvider, ResourceStack},
    surface_rules::SurfaceDensitySampler,
};
use serde_json::{Value, json};
use std::{path::PathBuf, process::Command};
fn run(command: &mut Command) -> String {
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "Java density oracle failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn stepped_volumes_match_vanilla() {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java=std::env::var_os("MINECRAFT_JAVA_HOME").or_else(||std::env::var_os("JAVA_HOME")).map(PathBuf::from)
        .unwrap_or_else(||PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
    let temp = tempfile::tempdir().unwrap();
    let version = game.join("versions/26.3");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
    assert_eq!(manifest["id"], "26.3");
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for lib in manifest["libraries"].as_array().unwrap() {
        if let Some(p) = lib["downloads"]["artifact"]["path"].as_str() {
            let p = game.join("libraries").join(p);
            if p.is_file() {
                paths.push(p);
            }
        }
    }
    let cp = std::env::join_paths(paths).unwrap();
    let source = temp.path().join("SteppedDensityOracle.java");
    std::fs::write(&source, include_str!("java/SteppedDensityOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(&source));
    let mut data = ResourceStack::open(&game).unwrap();
    let noise: Value = serde_json::from_slice(
        &data
            .read_builtin_data("data/minecraft/worldgen/noise/surface.json")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let gradient = |axis| json!({"type":"gradient","axis":axis,"from_coordinate":-32,"to_coordinate":32,"from_value":-0.7,"to_value":0.9});
    let mut rust = Vec::new();
    let mut java_fixtures = Vec::new();
    for y_scale in [0.0, 0.017] {
        let r =
            json!({"type":"noise","noise":"minecraft:surface","xz_scale":0.0375,"y_scale":y_scale});
        let mut j = r.clone();
        j["noise"] = noise.clone();
        for cell in [(4, 8), (8, 4)] {
            let wrap = |v| json!({"type":"interpolated","input":v,"cell_size_xz":cell.0,"cell_size_y":cell.1});
            rust.push(wrap(r.clone()));
            java_fixtures.push(wrap(j.clone()));
        }
        rust.push(r);
        java_fixtures.push(j);
    }
    let polynomial = json!({"type":"mul","left":gradient("x"),"right":{"type":"add","left":gradient("y"),"right":gradient("z")}});
    for input in [polynomial.clone(), gradient("y")] {
        let expression =
            json!({"type":"interpolated","input":input,"cell_size_xz":4,"cell_size_y":8});
        rust.push(expression.clone());
        java_fixtures.push(expression);
    }
    let rust_noise =
        json!({"type":"noise","noise":"minecraft:surface","xz_scale":0.0375,"y_scale":0.017});
    let mut java_noise = rust_noise.clone();
    java_noise["noise"] = noise.clone();
    let slice_start = rust.len();
    for axis in ["x", "y", "z"] {
        for coordinate in [-29_999_993, -16, -13, 0, 8, 13, 29_999_993] {
            for (rust_input, java_input) in [
                (polynomial.clone(), polynomial.clone()),
                (rust_noise.clone(), java_noise.clone()),
            ] {
                let slice = |input| {
                    json!({
                        "type":"slice", "axis":axis, "coordinate":coordinate,
                        "input":{"type":"interpolated", "cell_size_xz":4,
                                 "cell_size_y":8, "input":input}
                    })
                };
                rust.push(slice(rust_input));
                java_fixtures.push(slice(java_input));
            }
        }
    }
    for axis in ["x", "y", "z"] {
        let one_axis = json!({"type":"interpolated", "cell_size_xz":4,
            "cell_size_y":8, "input":gradient("y")});
        let expression = json!({"type":"slice", "axis":axis,
            "coordinate":3, "input":one_axis});
        rust.push(expression.clone());
        java_fixtures.push(expression);
        for coordinate in [-13, 8, 13] {
            let slice = |input| {
                json!({"type":"slice", "axis":axis,
                "coordinate":coordinate, "input":{"type":"interpolated", "cell_size_xz":8,
                    "cell_size_y":4, "input":input}})
            };
            rust.push(slice(rust_noise.clone()));
            java_fixtures.push(slice(java_noise.clone()));
        }
    }
    let interpolated = json!({"type":"interpolated", "cell_size_xz":4,
        "cell_size_y":8, "input":polynomial});
    let slice = |axis, coordinate, input| json!({"type":"slice", "axis":axis, "coordinate":coordinate, "input":input});
    for expression in [
        slice("x", -7, slice("y", 3, interpolated.clone())),
        json!({"type":"add", "left":interpolated.clone(),
            "right":slice("y", 3, interpolated.clone())}),
        json!({"type":"sub", "left":slice("y", -7, interpolated.clone()),
            "right":slice("y", 13, interpolated.clone())}),
        slice(
            "y",
            3,
            json!({"type":"cache", "input":interpolated.clone()}),
        ),
    ] {
        rust.push(expression.clone());
        java_fixtures.push(expression);
    }
    let surface_start = rust.len();
    for upper in [
        interpolated.clone(),
        slice("x", 13, interpolated.clone()),
        slice("z", -13, interpolated.clone()),
    ] {
        let expression = json!({"type":"find_top_surface", "density":1,
            "upper_bound":{"type":"add", "left":12,
                "right":{"type":"mul", "left":32, "right":upper}},
            "lower_bound":-64, "cell_height":4});
        rust.push(expression.clone());
        java_fixtures.push(expression);
    }
    let coordinate = slice("y", 3, interpolated);
    let nested = json!({"coordinate":coordinate.clone(), "points":[
        {"location":-1, "value":-0.5, "derivative":0.1},
        {"location":1, "value":0.75, "derivative":-0.2}]});
    let spline = json!({"type":"spline", "spline":{"coordinate":coordinate,
        "points":[{"location":-0.5, "value":nested, "derivative":0.25},
                  {"location":0.5, "value":0.75, "derivative":-0.1}]}});
    let expression = json!({"type":"add", "left":spline.clone(),
        "right":slice("x", -7, spline)});
    let spline_index = rust.len();
    rust.push(expression.clone());
    java_fixtures.push(expression);
    let zero = json!({"type":"gradient", "axis":"y", "from_coordinate":0,
        "to_coordinate":1, "from_value":0.0, "to_value":0.0});
    for input in [
        json!({"type":"div", "left":gradient("x"), "right":zero.clone()}),
        json!({"type":"div", "left":zero.clone(), "right":zero.clone()}),
        json!({"type":"mul", "left":zero, "right":{"type":"div", "left":1,
            "right":gradient("z")}}),
    ] {
        for axis in ["x", "y", "z"] {
            let expression = json!({"type":"slice", "axis":axis, "coordinate":3,
                "input":{"type":"interpolated", "cell_size_xz":4, "cell_size_y":8,
                    "input":input}});
            rust.push(expression.clone());
            java_fixtures.push(expression);
        }
    }
    let special = json!({"type":"interpolated", "cell_size_xz":4, "cell_size_y":8,
        "input":{"type":"div", "left":gradient("x"), "right":zero}});
    let height = json!({"type":"find_top_surface", "density":1,
        "upper_bound":{"type":"add", "left":12, "right":{"type":"mul", "left":32,
            "right":{"type":"interpolated", "cell_size_xz":4, "cell_size_y":8,
                "input":gradient("y")}}}, "lower_bound":-64, "cell_height":4});
    let special_height = json!({"type":"find_top_surface", "density":special.clone(),
        "upper_bound":16, "lower_bound":-16, "cell_height":4});
    for expression in [
        slice(
            "z",
            3,
            json!({"type":"add", "left":special.clone(), "right":gradient("z")}),
        ),
        slice("x", -7, slice("z", 3, special.clone())),
        slice("y", -7, height.clone()),
        slice("y", 3, height.clone()),
        slice("y", 13, height),
        special_height.clone(),
        slice("z", 3, special_height.clone()),
        slice("z", 4, special_height),
    ] {
        rust.push(expression.clone());
        java_fixtures.push(expression);
    }
    let boundary_start = rust.len();
    for axis in ["x", "y", "z"] {
        for coordinate in [i32::MIN, i32::MAX] {
            for (cell_xz, cell_y) in [(4, 8), (1, 1)] {
                let expression = json!({"type":"slice", "axis":axis, "coordinate":coordinate,
                    "input":{"type":"interpolated", "cell_size_xz":cell_xz, "cell_size_y":cell_y,
                        "input":{"type":"distance_to_point", "metric":"euclidean",
                            "point":[0,0,0]}}});
                rust.push(expression.clone());
                java_fixtures.push(expression);
            }
        }
    }
    let volumes = vec![
        json!({"min":[0,-16,0],"size":[4,5,4],"step":[4,4,4]}),
        json!({"min":[-13,-17,9],"size":[4,5,3],"step":[4,4,4]}),
        json!({"min":[8,0,-12],"size":[4,1,5],"step":[4,1,4]}),
        json!({"min":[-8,-16,16],"size":[3,4,3],"step":[4,8,4]}),
        json!({"min":[1,3,-5],"size":[4,5,3],"step":[2,3,4]}),
        json!({"min":[1,8,-5],"size":[1,4,1],"step":[4,4,4]}),
        json!({"min":[-7,-11,13],"size":[9,13,5],"step":[1,1,1]}),
        json!({"min":[8,8,8],"size":[1,1,1],"step":[1,1,1]}),
        json!({"min":[8,8,8],"size":[1,1,1],"step":[4,4,4]}),
    ];
    let input = temp.path().join("cases.json");
    std::fs::write(
        &input,
        serde_json::to_vec(&json!({"fixtures":java_fixtures,"volumes":volumes})).unwrap(),
    )
    .unwrap();
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("SteppedDensityOracle")
        .arg(&input));
    let mut expected = Vec::<Option<Vec<u32>>>::new();
    for line in output.lines() {
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("S") => expected.push(Some(Vec::new())),
            Some("E") => expected.push(None),
            Some("P") => expected
                .last_mut()
                .unwrap()
                .as_mut()
                .unwrap()
                .push(parts.next().unwrap().parse::<i32>().unwrap() as u32),
            _ => {}
        }
    }
    assert_eq!(expected.len(), 2 * rust.len() * volumes.len());
    let mut group = 0;
    let mut compared_samples = 0;
    let mut boundary_errors = 0;
    for algorithm in [WorldgenRandom::Legacy, WorldgenRandom::Xoroshiro] {
        let mut compiler = DensityCompiler::with_world_seed(&mut data, 2345, algorithm);
        let functions: Vec<_> = rust.iter().map(|v| compiler.compile(v).unwrap()).collect();
        let mut evaluator = DensityEvaluator::default();
        for (fixture, function) in functions.iter().enumerate() {
            for (vi, v) in volumes.iter().enumerate() {
                let min = [0, 1, 2].map(|i| v["min"][i].as_i64().unwrap() as i32);
                let size = [0, 1, 2].map(|i| v["size"][i].as_u64().unwrap() as u32);
                let step = [0, 1, 2].map(|i| v["step"][i].as_i64().unwrap() as i32);
                let actual = evaluator.sample_stepped_volume(function, min, size, step);
                match &expected[group] {
                    Some(expected) => {
                        compared_samples += expected.len();
                        assert_eq!(
                            actual
                                .unwrap_or_else(|error| panic!(
                                    "fixture {fixture} volume {vi} mode {algorithm:?}: {error}; {}",
                                    rust[fixture]
                                ))
                                .iter()
                                .map(|v| v.to_bits())
                                .collect::<Vec<_>>(),
                            *expected,
                            "fixture {fixture} volume {vi} mode {algorithm:?}"
                        );
                    }
                    None => {
                        assert!(
                            fixture >= boundary_start,
                            "unexpected Java failure in fixture {fixture}"
                        );
                        assert!(
                            actual.is_err(),
                            "Java rejected fixture {fixture} volume {vi} mode {algorithm:?}"
                        );
                        boundary_errors += 1;
                    }
                }
                group += 1;
            }
        }
    }
    assert!(
        boundary_errors > 0,
        "Java boundary failures were not exercised"
    );
    eprintln!(
        "compared {compared_samples} density values in {group} volumes; Java rejected {boundary_errors} boundary volumes"
    );
    for (mode, algorithm) in [WorldgenRandom::Legacy, WorldgenRandom::Xoroshiro]
        .into_iter()
        .enumerate()
    {
        for fields in [
            [0, 1, 2, 3, 4, 5],
            [
                slice_start,
                slice_start + 1,
                slice_start + 2,
                slice_start + 3,
                surface_start,
                spline_index,
            ],
        ] {
            let definition = json!({"noise":{"min_y":-16,"height":32},"legacy_random_source":matches!(algorithm,WorldgenRandom::Legacy),
                "noise_router":{"final_density":0,"temperature":rust[fields[0]],"vegetation":rust[fields[1]],"continents":rust[fields[2]],
                    "erosion":rust[fields[3]],"depth":rust[fields[4]],"ridges":rust[fields[5]],"chunk_surface_level":0}});
            let router = NoiseRouter::from_json_without_terrain_adjustments(
                &mut data,
                &serde_json::to_vec(&definition).unwrap(),
                2345,
            )
            .unwrap();
            let mut evaluator = DensityEvaluator::default();
            let actual = router
                .sample_climate_volume(&mut evaluator, [0, -4, 0], [4, 5, 4])
                .unwrap();
            for (index, sample) in actual.iter().enumerate() {
                for (field, &fixture) in fields.iter().enumerate() {
                    let java_group = mode * rust.len() * volumes.len() + fixture * volumes.len();
                    assert_eq!(
                        sample[field].to_bits(),
                        expected[java_group].as_ref().unwrap()[index],
                        "climate field {field}, fixture {fixture}, index {index}"
                    );
                }
            }
        }
        for fixture in [slice_start + 1, surface_start, spline_index] {
            let definition = json!({"noise":{"min_y":-16,"height":32},
                "legacy_random_source":matches!(algorithm,WorldgenRandom::Legacy),
                "noise_router":{"final_density":rust[fixture],"temperature":0,"vegetation":0,
                    "continents":0,"erosion":0,"depth":0,"ridges":0,"chunk_surface_level":0}});
            let router = NoiseRouter::from_json_without_terrain_adjustments(
                &mut data,
                &serde_json::to_vec(&definition).unwrap(),
                2345,
            )
            .unwrap();
            let actual = router
                .sample_block_volume(
                    &mut DensityEvaluator::default(),
                    RouterField::FinalDensity,
                    [-7, -11, 13],
                    [9, 13, 5],
                )
                .unwrap();
            let java_group = mode * rust.len() * volumes.len() + fixture * volumes.len() + 6;
            assert_eq!(
                actual
                    .iter()
                    .map(|value| value.to_bits())
                    .collect::<Vec<_>>(),
                *expected[java_group].as_ref().unwrap(),
                "final density fixture {fixture}, mode {algorithm:?}"
            );
            let mut surface = SurfaceDensitySampler::without_terrain_adjustments(
                &mut data,
                2345,
                algorithm,
                [-7, -11, 13],
                [9, 13, 5],
            )
            .unwrap();
            let mut index = 0;
            for z in 13..18 {
                for x in -7..2 {
                    for y in -11..2 {
                        assert_eq!(
                            surface
                                .sample(&rust[fixture], true, x, y, z)
                                .unwrap()
                                .to_bits(),
                            expected[java_group].as_ref().unwrap()[index],
                            "surface density fixture {fixture}, mode {algorithm:?}, sample {index}"
                        );
                        index += 1;
                    }
                }
            }
        }
    }
}
