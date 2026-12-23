use std::time::Duration;
use ureq::http::{Response, StatusCode};

pub(super) const DEFAULT: Duration = Duration::from_secs(9);
const KERNELS: Duration = Duration::from_secs(90);
const HEADER: &str = "x-variant1-kernel-drain";

pub(super) fn grace<T>(response: &Response<T>) -> Duration {
    if response.status() == StatusCode::ACCEPTED
        && response
            .headers()
            .get_all(HEADER)
            .iter()
            .map(|value| value.as_bytes())
            .eq([b"pending".as_slice()])
    {
        KERNELS
    } else {
        DEFAULT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(status: u16, values: &[&str]) -> Response<()> {
        let mut reply = Response::builder().status(status);
        for value in values {
            reply = reply.header(HEADER, *value);
        }
        reply.body(()).unwrap()
    }

    #[test]
    fn only_the_native_accepted_response_can_extend_the_wait() {
        let pending = result(202, &["pending"]);
        assert_eq!(grace(&pending), Duration::from_secs(90));
        for status in [200, 204, 401, 500] {
            assert_eq!(grace(&result(status, &["pending"])), DEFAULT);
        }
        for values in [
            &[][..],
            &[""],
            &["90"],
            &["Pending"],
            &["pending, pending"],
            &["pending", "pending"],
            &["pending", "unavailable"],
        ] {
            assert_eq!(grace(&result(202, values)), Duration::from_secs(9));
        }
    }
}
