//! 本机 libunftp 服务上的端到端测试：探测、多区间并行下载与前缀续传。
use super::{
    parse,
    plan::{initial_layout, FtpPlan},
    redacted_locator, session,
};
use crate::http::{CancellationToken, StreamEvent, BUFFER_SIZE};
use crate::transfer::RangedPlan;
use libunftp::ServerBuilder;
use std::{path::PathBuf, sync::Arc};
use unftp_sbe_fs::Filesystem;

const SIZE: usize = 3 * 1024 * 1024 + 123;

fn content() -> Vec<u8> {
    (0..SIZE).map(|index| (index * 31 % 251) as u8).collect()
}

/// 启动只读根目录的本机服务；每个测试使用独立被动端口段，避免并行抢端口。
async fn serve(tag: &str, passive: std::ops::RangeInclusive<u16>) -> (u16, String) {
    let root: PathBuf =
        std::env::temp_dir().join(format!("opentdm-ftp-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("data.bin"), content()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = ServerBuilder::new(Box::new(move || Filesystem::new(root.clone()).unwrap()))
        .passive_ports(passive)
        .build()
        .unwrap();
    tokio::spawn(async move {
        let _ = server.listen_with_listener(listener).await;
    });
    (port, format!("ftp://127.0.0.1:{port}/data.bin"))
}

async fn plan_for(raw: &str, connections: u8) -> FtpPlan {
    let location = parse(raw).unwrap();
    let facts = session::probe(&location, &CancellationToken::new())
        .await
        .unwrap();
    let layout = initial_layout(&facts);
    FtpPlan::new(
        location,
        redacted_locator(raw).unwrap(),
        facts,
        connections,
        layout,
        crate::http::limit::RequestLimiter::default(),
    )
    .unwrap()
}

async fn drain(plan: &FtpPlan, index: usize, prefix: u64) -> Vec<(u64, Vec<u8>)> {
    let mut stream = plan
        .open_range(index, prefix, CancellationToken::new())
        .await
        .unwrap();
    let mut buffer = vec![0u8; BUFFER_SIZE];
    let mut chunks = Vec::new();
    loop {
        match stream.next(&mut buffer).await.unwrap() {
            StreamEvent::Data { offset, length } => chunks.push((offset, buffer[..length].to_vec())),
            StreamEvent::Complete => return chunks,
            StreamEvent::Restart { .. } => panic!("可续传来源不应要求重置"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn probe_reports_size_and_resume_capability() {
    let (_, raw) = serve("probe", 50000..=50099).await;
    let location = parse(&raw).unwrap();
    let facts = session::probe(&location, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(facts.size, SIZE as u64);
    assert!(facts.resumable, "服务端支持 REST 与 MDTM");
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_ranges_reassemble_the_exact_file() {
    let (_, raw) = serve("parallel", 50100..=50199).await;
    let plan = Arc::new(plan_for(&raw, 4).await);
    let mut tasks = Vec::new();
    for index in 0..plan.ranges().len() {
        let plan = plan.clone();
        tasks.push(tokio::spawn(async move { drain(&plan, index, 0).await }));
    }
    let mut assembled = vec![0u8; SIZE];
    let mut received = 0;
    for task in tasks {
        for (offset, bytes) in task.await.unwrap() {
            assembled[offset as usize..offset as usize + bytes.len()].copy_from_slice(&bytes);
            received += bytes.len();
        }
    }
    assert_eq!(received, SIZE);
    assert!(assembled == content());
}

#[tokio::test(flavor = "multi_thread")]
async fn open_range_resumes_after_the_confirmed_prefix() {
    let (_, raw) = serve("resume", 50200..=50299).await;
    let plan = plan_for(&raw, 2).await;
    let range = plan.ranges()[1];
    let chunks = drain(&plan, 1, 1000).await;
    assert_eq!(chunks[0].0, range.start + 1000);
    let total: usize = chunks.iter().map(|(_, bytes)| bytes.len()).sum();
    assert_eq!(total as u64, range.end - range.start - 1000);
    let expected = content();
    for (offset, bytes) in chunks {
        assert_eq!(bytes, expected[offset as usize..offset as usize + bytes.len()]);
    }
}
