//! FTP 来源的应用层端到端：账号口令不入任务视图，下载完成后内容与来源逐字节一致。
use super::*;
use libunftp::ServerBuilder;
use super::disposition::remove;
use unftp_sbe_fs::Filesystem;

const SECRET: &str = "ftp-secret-pw";

#[tokio::test(flavor = "multi_thread")]
async fn ftp_task_with_login_completes_and_hides_the_secret() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("ftproot");
    fs::create_dir(&root).unwrap();
    let data = crate::media::wave(300_000);
    fs::write(root.join("file.bin"), &data).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let home = root.clone();
    let ftp = ServerBuilder::new(Box::new(move || Filesystem::new(home.clone()).unwrap()))
        .passive_ports(50300..=50399)
        .build()
        .unwrap();
    let worker = tokio::spawn(async move {
        let _ = ftp.listen_with_listener(listener).await;
    });
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let id = client
        .add(AddRequest {
            submission: "ftp-one".into(),
            url: format!("ftp://someone:{SECRET}@127.0.0.1:{port}/file.bin"),
            directory: directory.clone(),
            filename: None,
            connections: Some(4),
        })
        .await
        .unwrap()
        .id;
    let done = wait_task(&client, &id, |t| t.state == "completed" || t.error.is_some()).await;
    assert_eq!(done.state, "completed", "{:?}", done.error);
    assert_eq!(done.saved_bytes, data.len() as u64);
    assert_eq!(fs::read(directory.join("file.bin")).unwrap(), data);
    media::verify(&_store, &done, &data).await;
    let shown = format!("{:?}", client.list().await.unwrap());
    assert!(!shown.contains(SECRET));
    service.stop().await.unwrap();
    worker.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_an_ftp_task_erases_its_saved_login() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("ftproot");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file.bin"), vec![7u8; 100_000]).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let home = root.clone();
    let ftp = ServerBuilder::new(Box::new(move || Filesystem::new(home.clone()).unwrap()))
        .passive_ports(50400..=50499)
        .build()
        .unwrap();
    let worker = tokio::spawn(async move {
        let _ = ftp.listen_with_listener(listener).await;
    });
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let id = client
        .add(AddRequest {
            submission: "ftp-erase".into(),
            url: format!("ftp://someone:{SECRET}@127.0.0.1:{port}/file.bin"),
            directory,
            filename: None,
            connections: Some(2),
        })
        .await
        .unwrap()
        .id;
    wait_task(&client, &id, |t| t.state == "completed" || t.error.is_some()).await;
    let metadata = store.client();
    assert!(metadata.ftp_login(id.clone()).unwrap().resolve().await.unwrap().is_some());
    assert!(remove(&client, vec![id.clone()]).await.items[0].error.is_empty());
    assert!(metadata.ftp_login(id).unwrap().resolve().await.unwrap().is_none());
    service.stop().await.unwrap();
    worker.abort();
}
