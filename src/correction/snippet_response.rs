//! Service wrapper that substitutes snippet edits into `codeAction/resolve`
//! responses: lsp-types' `TextEdit` has no `snippet` member (jdt.ls
//! `SnippetTextEdit`), so [`super::handler::resolve`] hands the snippet values over in the
//! action's `data` and this wrapper writes them into the serialized edit.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use tower_lsp::jsonrpc::{Request, Response};
use tower_service::Service;

pub struct SnippetResponseRewrite<S> {
    inner: S,
}

impl<S> SnippetResponseRewrite<S> {
    pub fn new(inner: S) -> Self {
        Self { inner }
    }
}

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

impl<S> Service<Request> for SnippetResponseRewrite<S>
where
    S: Service<Request, Response = Option<Response>>,
    S::Future: Send + 'static,
    S::Error: 'static,
{
    type Response = Option<Response>;
    type Error = S::Error;
    type Future = BoxFuture<Result<Option<Response>, S::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request) -> Self::Future {
        if req.method() != "codeAction/resolve" {
            return Box::pin(self.inner.call(req));
        }
        let fut = self.inner.call(req);
        Box::pin(async move {
            let resp = fut.await?;
            Ok(resp.map(|r| {
                let (id, result) = r.into_parts();
                match result {
                    Ok(mut value) => {
                        super::snippet_edits::apply_patches(&mut value);
                        Response::from_ok(id, value)
                    }
                    Err(e) => Response::from_error(id, e),
                }
            }))
        })
    }
}
