//! Correct the scalar `TypeHierarchyItem.tags` field in lsp-types 0.94
//! to the array required by LSP 3.17, on requests and responses.

use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use tower_lsp::jsonrpc::{Request, Response};
use tower_service::Service;

pub struct TypeHierarchyTransport<S>(S);

impl<S> TypeHierarchyTransport<S> {
    pub fn new(inner: S) -> Self {
        Self(inner)
    }
}

impl<S> Service<Request> for TypeHierarchyTransport<S>
where
    S: Service<Request, Response = Option<Response>>,
    S::Future: Send + 'static,
    S::Error: 'static,
{
    type Response = Option<Response>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, req: Request) -> Self::Future {
        if !matches!(
            req.method(),
            "textDocument/prepareTypeHierarchy"
                | "typeHierarchy/supertypes"
                | "typeHierarchy/subtypes"
        ) {
            return Box::pin(self.0.call(req));
        }
        let (method, id, params) = req.into_parts();
        let mut params = params.unwrap_or(Value::Null);
        if let Some(item) = params.get_mut("item").and_then(Value::as_object_mut) {
            if let Some(tags) = item.get("tags").and_then(Value::as_array) {
                let tag = tags.first().cloned();
                match tag {
                    Some(tag) => {
                        item.insert("tags".into(), tag);
                    }
                    None => {
                        item.remove("tags");
                    }
                }
            }
        }
        let mut request = Request::build(method).params(params);
        if let Some(id) = id {
            request = request.id(id);
        }
        let future = self.0.call(request.finish());
        Box::pin(async move {
            Ok(future.await?.map(|response| {
                let (id, result) = response.into_parts();
                match result {
                    Ok(mut result) => {
                        if let Some(items) = result.as_array_mut() {
                            for item in items {
                                let tags = item
                                    .get("tags")
                                    .cloned()
                                    .map_or_else(|| json!([]), |tag| json!([tag]));
                                item["tags"] = tags;
                            }
                        }
                        Response::from_ok(id, result)
                    }
                    Err(error) => Response::from_error(id, error),
                }
            }))
        })
    }
}
