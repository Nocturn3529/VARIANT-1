use super::*;

#[test]
fn multi_gpu_shares_only_include_known_processes_and_never_exceed_device_load() {
    let owned = BTreeMap::from([(71, "Host"), (72, "Python")]);
    let mut probes = 0;
    let rows = read(&owned, |query| {
        probes += 1;
        match probes {
            1 => {
                assert_eq!(query, DEVICES);
                Some(b"2, Card 2, 8192, 128, 8064, 72, 44, 11.5, 100\r\n0, Card 0, 4000, 1300, 2700, 40, 66, 22.25, 160\n".to_vec())
            }
            2 => {
                assert_eq!(query, PROCESSES);
                Some(b"# gpu pid type sm mem command\n0 71 C 10 0 private-name\n0 72 C 35 0 private-name\n2 71 C 4 0 private-name\n2 71 C 4 0 private-name\n2 72 C 9 0 private-name\n2 888 C 50 0 private-name\n3 71 C 6 0 private-name\n".to_vec())
            }
            _ => panic!("unexpected probe"),
        }
    });
    assert_eq!(probes, 2);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["index"], 0);
    assert_eq!(rows[0]["variant1_utilization_pct"], 40.0);
    assert_eq!(rows[1]["index"], 2);
    assert_eq!(rows[1]["variant1_utilization_pct"], 13.0);
    assert_eq!(rows[1]["utilization_pct"], 72.0);
    assert_eq!(rows[1]["vram_total_mb"], 8192);
    assert_eq!(rows[1]["vram_free_mb"], 8064);
    assert_eq!(rows[1]["power_draw_w"], 11.5);
    assert!(!json!(rows).to_string().contains("private-name"));
    assert!(!json!(rows).to_string().contains("888"));
}

#[test]
fn unsupported_and_malformed_measurements_preserve_unknowns() {
    let owned = BTreeMap::from([(71, "Host")]);
    let rows = read(&owned, |query| {
        (query == DEVICES).then(|| b"not a row\n?, Bad, 8, 4, 4, 5, 6, 7, 8\n1,,8,4,4,5,6,7,8\n1, Card, 10, 12, N/A, 35, [Not Supported], NaN, -1\n1, Duplicate, 2, 1, 1, 10, 2, 3, 4\n4, Card 4, N/A, N/A, N/A, 101, 2000, inf, [N/A]\n".to_vec())
    });
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["name"], "Card");
    for row in &rows {
        for field in [
            "vram_used_mb",
            "vram_free_mb",
            "temperature_c",
            "power_draw_w",
            "power_limit_w",
            "variant1_utilization_pct",
        ] {
            assert_eq!(row.get(field), Some(&Value::Null));
        }
    }
    assert_eq!(rows[0]["utilization_pct"], 35.0);
    assert!(rows[1]["utilization_pct"].is_null());
    assert!(read(&owned, |_| None).is_empty());
    assert!(read(&owned, |_| Some(vec![0xff])).is_empty());
}

#[test]
fn output_and_card_count_are_bounded_and_idle_devices_skip_process_queries() {
    let owned = BTreeMap::from([(71, "Host")]);
    let mut inventory = String::new();
    for index in 0..MAX_DEVICES + 10 {
        inventory.push_str(&format!("{index}, Idle, 8, 2, 6, 0, 44, 1, 10\n"));
    }
    let rows = read(&owned, |query| {
        assert_eq!(query, DEVICES);
        Some(inventory.as_bytes().to_vec())
    });
    assert_eq!(rows.len(), MAX_DEVICES);
    assert!(rows
        .iter()
        .all(|row| row["variant1_utilization_pct"] == 0.0));
    let mut bytes = inventory.into_bytes();
    bytes.resize(MAX_BYTES + 1, b' ');
    assert!(read(&owned, |_| Some(bytes.clone())).is_empty());
}

#[test]
fn operations_uses_maxima_per_device_across_the_history_window() {
    let history = std::collections::VecDeque::from([
        json!({"gpus":[{"utilization_pct":40,"vram_used_mb":500,"temperature_c":33,
            "variant1_utilization_pct":7.5,"power_draw_w":12.75}]}),
        json!({"gpus":[{"utilization_pct":65,"vram_used_mb":128,"variant1_utilization_pct":4},
            {"power_draw_w":null,"temperature_c":47,"utilization_pct":0}]}),
        json!({"gpus":[]}),
    ]);
    let mut peaks = json!({"variant1_rss_mb":40});
    super::super::gpu_peaks(&history, &mut peaks);
    assert_eq!(
        peaks,
        json!({"gpu_utilization_pct":65,"variant1_gpu_utilization_pct":7.5,
        "vram_used_mb":500,"temperature_c":47,"power_draw_w":12.75,"variant1_rss_mb":40})
    );
}
