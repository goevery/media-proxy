//! Raw delivery.

use crate::server::{AuthorizedDelivery, NOT_IMPLEMENTED};
use hyper::StatusCode;

pub(crate) fn serve(delivery: AuthorizedDelivery<'_>, _bucket: &str) -> (StatusCode, &'static str) {
    debug_assert!(delivery.is_raw());

    NOT_IMPLEMENTED
}
