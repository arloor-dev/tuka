use super::*;

fn stats(name: &str, metric: &str, mut values: Vec<u128>) {
    values.sort_unstable();
    let n = values.len();
    println!(
        "PERF {name} {metric} {} {} n={n}",
        values[(n - 1) / 2],
        values[(n * 95).div_ceil(100) - 1]
    );
}
#[test]
#[ignore = "release benchmark"]
fn runtime_perf_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let provider = provider();
    for n in [100, 1000, 10000] {
        for count in [0, 16, 128] {
            for mode in if count == 0 {
                &["new"][..]
            } else {
                &["new", "ack", "summary", "imported", "fork"][..]
            } {
                let (state, session) = fixture(n, count, mode);
                let tasks = Tasks::open(&session, coding(&dir), Options::default()).unwrap();
                tasks
                    .shared
                    .edit(|b| {
                        b.state = state;
                        Ok(())
                    })
                    .unwrap();
                let name = format!("delivery/{mode}/{n}/{count}");
                let mut samples = [vec![], vec![], vec![], vec![]];
                for i in 0..33 {
                    SAMPLE.take();
                    let t = Instant::now();
                    let note = delivery(&tasks, &session).unwrap();
                    let elapsed = t.elapsed().as_nanos();
                    let s = SAMPLE.take();
                    black_box(&note);
                    if i >= 3 {
                        for (metric, v) in samples.iter_mut().zip([
                            elapsed,
                            s.hold,
                            s.scanned as u128,
                            s.parsed as u128,
                        ]) {
                            metric.push(v)
                        }
                    }
                }
                for (metric, v) in ["total_ns", "lock_ns", "events", "parses"]
                    .into_iter()
                    .zip(samples)
                {
                    stats(&name, metric, v)
                }
                if count == 16 && matches!(*mode, "new" | "summary") {
                    let req = Request {
                        route: provider.route(),
                        prefix: &Prefix::default(),
                        cache_key: "fixture",
                        history: session.history(provider.route()).unwrap(),
                        purpose: Purpose::Generate,
                        tail: Tail::default(),
                        max_output_tokens: None,
                    };
                    let mut times = vec![];
                    for i in 0..33 {
                        let t = Instant::now();
                        let body = provider.encode(&req).unwrap();
                        if i >= 3 {
                            times.push(t.elapsed().as_nanos())
                        }
                        black_box(body);
                    }
                    stats(&name, "encode_ns", times);
                }
            }
        }
    }
}

struct MeasuredStore(tuka_store::Store);
impl Documents for MeasuredStore {
    fn get(&self, scope: &Scope, key: &str) -> Result<Option<tuka_runtime::Document>> {
        self.0.get(scope, key)
    }
    fn put(&self, scope: &Scope, key: &str, revision: u64, body: &[u8]) -> Result<u64> {
        let t = Instant::now();
        let result = self.0.put(scope, key, revision, body);
        record(|s| s.put += t.elapsed().as_nanos());
        result
    }
}

#[test]
#[ignore = "release benchmark"]
fn runtime_perf_persistence() {
    // Rotate thread creation to avoid systematically waking the claimant
    // last at the barrier. Keep the original order for paired comparisons.
    let fixed_order = std::env::var_os("TUKA_PERF_FIXED_ORDER").is_some();
    // Larger samples for a noisy case needn't repeat every large DB write.
    let batches = std::env::var("TUKA_PERF_BATCHES")
        .map(|n| n.parse::<usize>().expect("number of measured batches"))
        .unwrap_or(120);
    assert!(batches >= 30);
    let cases = std::env::var("TUKA_PERF_CASES").ok();
    let mut selected = 0;
    for size in [64, 16384] {
        for (writers, racing) in [
            (1, false),
            (8, false),
            (16, false),
            (1, true),
            (8, true),
            (16, true),
        ] {
            let phase = if racing { "overlap" } else { "persistence" };
            let name = format!("{phase}/{size}/{writers}");
            if let Some(filter) = &cases
                && !filter.split(',').any(|case| case == name)
            {
                continue;
            }
            selected += 1;
            let dir = tempfile::tempdir().unwrap();
            let db = Arc::new(MeasuredStore(
                tuka_store::Store::open(dir.path().join("db"), None).unwrap(),
            ));
            let book = TaskBook::load(scope(), Some(db)).unwrap();
            let metrics = [
                "wait_ns",
                "lock_ns",
                "serialize_ns",
                "bytes",
                "put_ns",
                "list_ns",
                "writes_per_s",
                "claim_ack_ns",
                "list_wait_ns",
                "list_lock_ns",
                "claim_wait_ns",
                "claim_lock_ns",
                "claim_bytes",
            ];
            let mut samples = metrics.map(|_| Vec::new());
            let mut claim_sizes = std::collections::BTreeMap::<usize, Vec<u128>>::new();
            for round in 0..batches + 3 {
                let mut state = State::new(scope());
                // The competing await reads a terminal task from an earlier
                // run, keeping all 16 active slots available to the writers.
                let ready = racing.then(|| {
                    let id = reserve(&mut state, 16);
                    state
                        .finish(&id, Err(Error::Cancelled), Usage::default())
                        .unwrap();
                    id
                });
                let ids = (0..writers)
                    .map(|i| reserve(&mut state, i))
                    .collect::<Vec<_>>();
                book.edit(|b| {
                    b.state = state;
                    Ok(())
                })
                .unwrap();
                let claim = Caller {
                    anchor: "await".into(),
                    ..caller(0)
                };
                let receive = |id: &TaskId| {
                    SAMPLE.take();
                    let t = Instant::now();
                    let row = book
                        .edit(|b| Ok(b.state.jobs.get_mut(id).unwrap().payload(&claim)))
                        .unwrap();
                    assert!(row.get("result").is_some());
                    book.edit(|b| b.state.acknowledge(&claim)).unwrap();
                    (t.elapsed().as_nanos(), SAMPLE.take())
                };
                let participants = writers + 1 + usize::from(racing);
                let gate = Barrier::new(participants + 1);
                let (elapsed, (list, reader), writes, (claim_time, receiver)) =
                    std::thread::scope(|threads| {
                        let book = &book;
                        let gate = &gate;
                        let mut handles = Vec::with_capacity(writers);
                        let mut reader = None;
                        let mut awaiter = None;
                        for pos in 0..participants {
                            let i = if fixed_order {
                                pos
                            } else {
                                (round + pos) % participants
                            };
                            if i == writers {
                                reader = Some(threads.spawn(|| {
                                    SAMPLE.take();
                                    gate.wait();
                                    let t = Instant::now();
                                    assert_eq!(
                                        book.list().unwrap().len(),
                                        writers + usize::from(racing)
                                    );
                                    (t.elapsed().as_nanos(), SAMPLE.take())
                                }));
                            } else if i > writers {
                                let id = ready.as_ref().unwrap();
                                awaiter = Some(threads.spawn(move || {
                                    gate.wait();
                                    receive(id)
                                }));
                            } else {
                                let id = &ids[i];
                                handles.push(threads.spawn(move || {
                                    let report = if i == 1 {
                                        Err(Error::Cancelled)
                                    } else {
                                        Ok(Completed::Coding(Box::new(CodingReport {
                                            summary: "x".repeat(size),
                                            model: "mock".into(),
                                            changed_files: vec![],
                                            file_checks: vec![],
                                            verification: vec![],
                                            blockers: vec![],
                                            steps: 0,
                                            step_records: vec![],
                                            partial: false,
                                            stop_reason: "completed".into(),
                                            run_id: "child".into(),
                                            subagent_app_name: NAME.into(),
                                            subagent_session_id: id.0.clone(),
                                            usage: Value::Null,
                                            compaction: None,
                                        })))
                                    };
                                    SAMPLE.take();
                                    gate.wait();
                                    book.edit(|b| b.state.finish(id, report, Usage::default()))
                                        .unwrap();
                                    SAMPLE.take()
                                }));
                            }
                        }
                        let t = Instant::now();
                        gate.wait();
                        let writes = handles
                            .into_iter()
                            .map(|h| h.join().unwrap())
                            .collect::<Vec<_>>();
                        let elapsed = t.elapsed().as_nanos();
                        let list = reader.unwrap().join().unwrap();
                        let claim_time = match awaiter {
                            Some(h) => h.join().unwrap(),
                            None => receive(&ids[0]),
                        };
                        (elapsed, list, writes, claim_time)
                    });
                if round >= 3 {
                    // A single writer can finish before, between or after
                    // the two claim writes. Compare like-sized snapshots
                    // without controlling which thread acquires the lock.
                    if racing && writers == 1 {
                        claim_sizes
                            .entry(receiver.bytes)
                            .or_default()
                            .push(claim_time);
                    }
                    for s in writes {
                        for (v, m) in samples.iter_mut().zip([
                            s.wait,
                            s.hold,
                            s.serialize,
                            s.bytes as u128,
                            s.put,
                        ]) {
                            v.push(m)
                        }
                    }
                    for (v, m) in samples[5..].iter_mut().zip([
                        list,
                        writers as u128 * 1_000_000_000 / elapsed.max(1),
                        claim_time,
                        reader.wait,
                        reader.hold,
                        receiver.wait,
                        receiver.hold,
                        receiver.bytes as u128,
                    ]) {
                        v.push(m);
                    }
                }
            }
            for (metric, v) in metrics.into_iter().zip(samples) {
                stats(&name, metric, v)
            }
            for (bytes, times) in claim_sizes {
                if times.len() >= 30 {
                    stats(&format!("{name}/bytes/{bytes}"), "claim_ack_ns", times);
                }
            }
        }
    }
    if let Some(filter) = cases {
        assert_eq!(
            selected,
            filter.split(',').count(),
            "unknown or duplicate case"
        );
    }
}
