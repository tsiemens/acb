use super::basic::SError;

/// Used to permit multiple http get implementation/libraries.
/// Depending on if this is being run in the standalone CLI app or in wasm/
/// a browser, we need multiple http libraries right now because they don't
/// all quite work in all cases, particularly because of inconsistent CORS mode
/// support. This can also be used to avoid compilation conflicts for library
/// incompatabilities between native HTTP clients and wasm-bindgen.
///
/// async_trait is required to be able to instantiate a Box<dyn HttpRequester>
/// of this. This is because rust doesn't have full native support for returning Futures
/// from traits right now. This is marked ?Sync (not sync) because compiling against
/// wasm will break otherwise, since the underlying core types are not Sync/Send in
/// that mode. We don't actually need this to be thread-safe, so it's not an issue for now.
/// See https://smallcultfollowing.com/babysteps/blog/2019/10/26/async-fn-in-traits-are-hard/
///
/// Also note that we're doing this rather than simply passing around a function pointer
/// because you aren't allowed to have raw async function pointers.
#[async_trait::async_trait(?Send)]
pub trait HttpRequester {
    async fn get(&self, url: &str) -> Result<String, SError>;
}

#[cfg(all(not(target_arch = "wasm32"), feature = "http_standalone"))]
pub mod standalone {
    use crate::util::basic::SError;

    use super::HttpRequester;

    pub struct StandaloneAppRequester;

    impl StandaloneAppRequester {
        pub fn new() -> StandaloneAppRequester {
            StandaloneAppRequester {}
        }

        pub fn new_boxed() -> Box<StandaloneAppRequester> {
            Box::new(StandaloneAppRequester::new())
        }
    }

    #[async_trait::async_trait(?Send)]
    impl HttpRequester for StandaloneAppRequester {
        async fn get(&self, url: &str) -> Result<String, SError> {
            // ureq is a blocking client with no tokio dependency. Run it on
            // async_std's blocking thread pool so it doesn't stall the executor.
            // (This only _has_ to be actually async for wasm, which uses web-sys.)
            let url = url.to_string();
            let body_text = async_std::task::spawn_blocking(move || {
                ureq::get(&url)
                    .call()
                    .and_then(|mut resp| resp.body_mut().read_to_string())
                    .map_err(|e| format!("{}", e))
            })
            .await?;
            Ok(body_text)
        }
    }
}

#[cfg(any(test, feature = "testlib"))]
pub mod testlib {
    use crate::util::basic::SError;

    use super::HttpRequester;

    pub struct UnusableHttpRequester {}

    impl UnusableHttpRequester {
        pub fn new_boxed() -> Box<Self> {
            Box::new(Self {})
        }
    }

    #[async_trait::async_trait(?Send)]
    impl HttpRequester for UnusableHttpRequester {
        async fn get(&self, _url: &str) -> Result<String, SError> {
            panic!();
        }
    }
}
