//! What `put` writes (section 3 of the spec).

use std::path::PathBuf;

use axum::body::Bytes;

use super::StorageError;
use super::read::ByteStream;

/// The bytes of a `put`: `Bytes`, `Vec<u8>` and `&'static [u8]` convert into it; a stream, a
/// reader or a file go through [`Body::stream`], [`Body::reader`] and [`Body::file`].
pub struct Body(pub(crate) Inner);

pub(crate) enum Inner {
    Bytes(Bytes),
    Stream(ByteStream),
    Reader(std::pin::Pin<Box<dyn tokio::io::AsyncRead + Send>>),
    File(PathBuf),
}

impl Body {
    /// A stream of bytes; an error of the stream aborts the `put`.
    pub fn stream<S, E>(stream: S) -> Self
    where
        S: futures_util::Stream<Item = Result<Bytes, E>> + Send + 'static,
        E: std::error::Error + Send + Sync + 'static,
    {
        use futures_util::StreamExt;
        let stream =
            stream.map(|item| item.map_err(|error| StorageError::Io(std::io::Error::other(error))));
        Body(Inner::Stream(stream.boxed()))
    }

    /// A reader, read to its end.
    pub fn reader(reader: impl tokio::io::AsyncRead + Send + 'static) -> Self {
        Body(Inner::Reader(Box::pin(reader)))
    }

    /// A file, opened when the `put` starts.
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Body(Inner::File(path.into()))
    }

    /// A stream already of the storage's errors (the form's parts, the local route).
    pub(crate) fn from_byte_stream(stream: ByteStream) -> Self {
        Body(Inner::Stream(stream))
    }

    /// The size, when known before reading: the bytes'.
    pub(crate) fn known_size(&self) -> Option<u64> {
        match &self.0 {
            Inner::Bytes(bytes) => Some(bytes.len() as u64),
            _ => None,
        }
    }

    /// The bytes as a stream; a file is opened here ([`StorageError::Io`] when it cannot be).
    pub(crate) async fn into_stream(self) -> Result<ByteStream, StorageError> {
        use futures_util::{StreamExt, TryStreamExt, stream};
        use tokio_util::io::ReaderStream;
        match self.0 {
            Inner::Bytes(bytes) if bytes.is_empty() => Ok(stream::empty().boxed()),
            Inner::Bytes(bytes) => Ok(stream::once(async move { Ok(bytes) }).boxed()),
            Inner::Stream(stream) => Ok(stream),
            Inner::Reader(reader) => Ok(ReaderStream::new(reader).err_into().boxed()),
            Inner::File(path) => {
                let file = tokio::fs::File::open(path).await?;
                Ok(ReaderStream::new(file).err_into().boxed())
            }
        }
    }
}

impl From<Bytes> for Body {
    fn from(bytes: Bytes) -> Self {
        Body(Inner::Bytes(bytes))
    }
}

impl From<Vec<u8>> for Body {
    fn from(bytes: Vec<u8>) -> Self {
        Body(Inner::Bytes(Bytes::from(bytes)))
    }
}

impl From<&'static [u8]> for Body {
    fn from(bytes: &'static [u8]) -> Self {
        Body(Inner::Bytes(Bytes::from_static(bytes)))
    }
}

impl std::fmt::Debug for Body {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Inner::Bytes(bytes) => write!(f, "Body::Bytes({} bytes)", bytes.len()),
            Inner::Stream(_) => f.write_str("Body::Stream"),
            Inner::Reader(_) => f.write_str("Body::Reader"),
            Inner::File(path) => write!(f, "Body::File({})", path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{StreamExt, stream};

    async fn collect(body: Body) -> Result<Vec<u8>, StorageError> {
        let mut stream = body.into_stream().await?;
        let mut out = Vec::new();
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out)
    }

    #[tokio::test]
    async fn bytes_collect_to_themselves() {
        assert_eq!(
            collect(Body::from(b"hello".to_vec())).await.unwrap(),
            b"hello"
        );
        assert_eq!(
            collect(Body::from(&b"static"[..])).await.unwrap(),
            b"static"
        );
        assert_eq!(collect(Body::from(Bytes::from("x"))).await.unwrap(), b"x");
    }

    #[tokio::test]
    async fn empty_bytes_are_an_empty_stream() {
        let mut stream = Body::from(Bytes::new()).into_stream().await.unwrap();
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn a_stream_keeps_its_chunks_in_order() {
        let chunks = vec![
            Ok::<_, std::io::Error>(Bytes::from("ab")),
            Ok(Bytes::from("cd")),
            Ok(Bytes::from("e")),
        ];
        let body = Body::stream(stream::iter(chunks));
        assert_eq!(collect(body).await.unwrap(), b"abcde");
    }

    #[tokio::test]
    async fn a_reader_is_read_to_its_end() {
        let body = Body::reader(&b"from a reader"[..]);
        assert_eq!(collect(body).await.unwrap(), b"from a reader");
    }

    #[tokio::test]
    async fn a_file_is_read_to_its_end() {
        let path = std::env::temp_dir().join(format!(
            "rwfw-storage-body-{}-{}.bin",
            std::process::id(),
            uuid::Uuid::now_v7().simple()
        ));
        let content: Vec<u8> = (0..100_000u32).map(|n| (n % 251) as u8).collect();
        std::fs::write(&path, &content).unwrap();
        let result = collect(Body::file(&path)).await;
        std::fs::remove_file(&path).unwrap();
        assert_eq!(result.unwrap(), content);
    }

    #[tokio::test]
    async fn a_missing_file_is_an_io_error() {
        let path = std::env::temp_dir().join(format!(
            "rwfw-storage-body-missing-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let result = Body::file(path).into_stream().await;
        assert!(matches!(result, Err(StorageError::Io(_))));
    }

    #[tokio::test]
    async fn an_erroring_stream_yields_an_io_error() {
        let chunks = vec![Ok(Bytes::from("ok")), Err(std::io::Error::other("broken"))];
        let mut stream = Body::stream(stream::iter(chunks))
            .into_stream()
            .await
            .unwrap();
        assert_eq!(stream.next().await.unwrap().unwrap(), "ok");
        match stream.next().await {
            Some(Err(StorageError::Io(error))) => assert!(error.to_string().contains("broken")),
            other => panic!("expected an Io error, got {other:?}"),
        }
    }

    #[test]
    fn only_bytes_have_a_known_size() {
        assert_eq!(Body::from(b"abc".to_vec()).known_size(), Some(3));
        assert_eq!(Body::from(Bytes::new()).known_size(), Some(0));
        assert_eq!(Body::reader(&b"abc"[..]).known_size(), None);
        assert_eq!(Body::file("x").known_size(), None);
        let body = Body::stream(stream::iter(Vec::<Result<Bytes, std::io::Error>>::new()));
        assert_eq!(body.known_size(), None);
    }
}
