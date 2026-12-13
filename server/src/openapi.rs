use crate::handlers::{BuildInfo, ErrorResponse, IngestMetric, SuccessResponse, UrlPayload};
use utoipa::OpenApi;

#[derive(OpenApi)]
#[openapi(
    paths(
        crate::handlers::download_and_extract,
        crate::handlers::upload_and_extract,
        crate::handlers::ingest_metric,
        crate::handlers::info,
        crate::handlers::status,
        crate::handlers::k8s_live,
        crate::handlers::k8s_ready,
        crate::handlers::k8s_startup
    ),
    components(schemas(UrlPayload, SuccessResponse, ErrorResponse, IngestMetric, BuildInfo)),
    info(title = "Foundry Watcher API", version = "0.1.0")
)]
pub struct ApiDoc;
