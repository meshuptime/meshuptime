use std::future::Future;
use std::time::{Duration, Instant};

/// Poll `f` every `every` until it returns `Ok` or `timeout` elapses (then the last error).
pub async fn eventually<T, F, Fut>(
    timeout: Duration,
    every: Duration,
    mut f: F,
) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    let deadline = Instant::now() + timeout;
    loop {
        match f().await {
            Ok(v) => return Ok(v),
            Err(e) if Instant::now() >= deadline => {
                return Err(format!("not true after {timeout:?}: {e}"));
            }
            Err(_) => tokio::time::sleep(every).await,
        }
    }
}
