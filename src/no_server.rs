//! The server's entry points in a build without the `server` feature: the
//! client only. They refuse, so the commands still parse and say why.

use crate::ctx::{Ctx, Fail, R};

fn unavailable() -> R {
    eprintln!("This rworker was built without the server feature (the controller)");
    Err(Fail(1))
}

pub fn run(_ctx: &Ctx, _args: &[String]) -> R {
    unavailable()
}

pub(crate) mod socket {
    use crate::ctx::R;

    pub(crate) fn serve(_config: &str) -> R {
        super::unavailable()
    }

    pub(crate) fn request(_path: &str, _args: &[String]) -> R {
        super::unavailable()
    }
}

pub(crate) mod builder_gateway {
    use crate::ctx::{Ctx, R};

    pub(crate) fn run(_ctx: &Ctx, _args: &[String]) -> R {
        super::unavailable()
    }
}
