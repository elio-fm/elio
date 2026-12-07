mod broker;
mod cli;
pub(crate) mod client;
#[cfg(unix)]
pub(crate) mod elevated;
pub(crate) mod path;
#[allow(dead_code)]
pub(crate) mod protocol;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
#[allow(dead_code)]
mod windows;

#[cfg(unix)]
type Host = unix::Host;
#[cfg(windows)]
type Host = windows::Listener;
#[cfg(unix)]
type Stream = std::os::unix::net::UnixStream;
#[cfg(windows)]
type Stream = windows::Stream;

pub(crate) use cli::run_cli;

fn join_broker() -> std::io::Result<Stream> {
    #[cfg(unix)]
    match crate::elevated_session::context() {
        crate::elevated_session::InvocationContext::Elevated(user) => {
            return elevated::connect_as_invoking_user(user);
        }
        crate::elevated_session::InvocationContext::ElevatedUnresolved => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "invoking user could not be verified for coordination",
            ));
        }
        crate::elevated_session::InvocationContext::Normal
        | crate::elevated_session::InvocationContext::RootSession => {}
    }
    #[cfg(unix)]
    {
        match unix::join_or_host()? {
            unix::Join::Client(stream) => Ok(stream),
            unix::Join::Host(host) => {
                std::thread::Builder::new()
                    .name("elio-coordination-broker".into())
                    .spawn(move || broker::serve(host))?;
                match unix::join_or_host()? {
                    unix::Join::Client(stream) => Ok(stream),
                    unix::Join::Host(_) => {
                        Err(std::io::Error::other("broker disappeared during startup"))
                    }
                }
            }
        }
    }
    #[cfg(windows)]
    {
        match windows::connect_or_host()? {
            windows::ConnectOrHost::Connected(stream) => Ok(stream),
            windows::ConnectOrHost::Host(host) => {
                std::thread::Builder::new()
                    .name("elio-coordination-broker".into())
                    .spawn(move || broker::serve(host))?;
                match windows::connect_or_host()? {
                    windows::ConnectOrHost::Connected(stream) => Ok(stream),
                    windows::ConnectOrHost::Host(_) => {
                        Err(std::io::Error::other("broker disappeared during startup"))
                    }
                }
            }
        }
    }
}
