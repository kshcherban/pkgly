use super::HostedFile;
use serde_json::json;

#[tokio::test]
async fn hosted_file_backfill_matches_upload_and_only_fills_gaps() -> std::io::Result<()> {
    let upload = HostedFile::from_bytes(b"abc");
    let file = HostedFile::read(&b"abc"[..]).await?;
    assert_eq!(file, upload);
    let mut metadata = json!({"sha256":null,"description":"keep"});
    file.fill_missing(&mut metadata);
    assert_eq!(
        metadata,
        json!({"description":"keep","size":3,
        "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"})
    );
    let original = metadata.clone();
    HostedFile::from_bytes(b"").fill_missing(&mut metadata);
    assert_eq!(metadata, original);
    let mut partial = json!({"size":0});
    file.fill_missing(&mut partial);
    assert_eq!(partial["size"], 0);
    assert_eq!(partial["sha256"], original["sha256"]);
    Ok(())
}

#[tokio::test]
async fn hosted_file_streams_multiple_chunks_and_propagates_read_errors() -> std::io::Result<()> {
    let bytes = vec![0x55; 131_073];
    assert_eq!(
        HostedFile::read(bytes.as_slice()).await?,
        HostedFile::from_bytes(&bytes)
    );
    assert_eq!(
        HostedFile::read(tokio::io::empty()).await?,
        HostedFile::from_bytes(b"")
    );
    let reader = tokio_util::io::StreamReader::new(futures::stream::iter([
        Ok(bytes::Bytes::from_static(b"partial")),
        Err(std::io::Error::other("read failed")),
    ]));
    assert!(HostedFile::read(reader).await.is_err());
    Ok(())
}
