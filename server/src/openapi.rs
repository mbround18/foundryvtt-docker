use utoipa::OpenApi;
use crate::handlers::{UrlPayload, SuccessResponse, ErrorResponse, IngestMetric};

#[derive(OpenApi)]
#[openapi(
    paths(
        crate::handlers::download_and_extract,
        crate::handlers::upload_and_extract,
        crate::handlers::ingest_metric,
        crate::handlers::info
    ),
    components(schemas(UrlPayload, SuccessResponse, ErrorResponse, IngestMetric)),
    info(title = "Foundry Watcher API", version = "0.1.0")
)]
pub struct ApiDoc;
