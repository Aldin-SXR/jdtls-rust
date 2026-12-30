mod analysis;
mod classfile;
mod config;
mod correction;
mod document_store;
mod embedded_jar;
mod features;
mod handlers;
mod index;
mod javadoc;
mod lenient_uri;
mod ordering;
mod perf_trace;
mod project;
mod refactoring;
mod rewrite;
mod semantic_ast;
mod server;

use server::JavaLanguageServer;
use tower_lsp::{LspService, Server};
use tracing_subscriber::{fmt, EnvFilter};

#[tokio::main]
async fn main() {
    // Log to stderr so stdout stays clean for LSP JSON-RPC
    fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(EnvFilter::from_env("JDTLS_LOG"))
        .init();

    // jdt.ls launcher arguments: `-data <workspace>`.
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "-data") {
        if let Some(dir) = args.get(i + 1) {
            let _ = config::DATA_DIR.set(std::path::PathBuf::from(dir));
        }
    }

    for arg in &args {
        if let Some((key, value)) = arg.strip_prefix("-D").and_then(|a| a.split_once('=')) {
            if key == project::metadata::GENERATES_METADATA_FILES_AT_PROJECT_ROOT {
                project::metadata::set_property(Some(value.to_owned()));
            }
        }
    }
    project::metadata::set_metadata_area(&server::data_dir());

    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();

    let (service, socket) = LspService::build(JavaLanguageServer::new)
        .custom_method("java/organizeImports", JavaLanguageServer::organize_imports)
        .custom_method("java/cleanup", JavaLanguageServer::cleanup)
        .custom_method("java/getRefactorEdit", JavaLanguageServer::get_refactor_edit)
        .custom_method("java/getChangeSignatureInfo", JavaLanguageServer::get_change_signature_info)
        .custom_method("java/inferSelection", JavaLanguageServer::infer_selection)
        .custom_method("java/getMoveDestinations", JavaLanguageServer::get_move_destinations)
        .custom_method("java/extendedDocumentSymbol", JavaLanguageServer::extended_document_symbol)
        .custom_method("java/checkExtractInterfaceStatus", JavaLanguageServer::check_extract_interface_status)
        .custom_method("java/move", JavaLanguageServer::move_refactoring)
        .custom_method("workspace/textDocumentContent", JavaLanguageServer::text_document_content)
        .custom_method(
            "java/classFileContents",
            JavaLanguageServer::class_file_contents,
        )
        .custom_method(
            "java/resolveUnimplementedAccessors",
            JavaLanguageServer::resolve_unimplemented_accessors,
        )
        .custom_method(
            "java/generateAccessors",
            JavaLanguageServer::generate_accessors,
        )
        .custom_method(
            "java/checkConstructorsStatus",
            JavaLanguageServer::check_constructors_status,
        )
        .custom_method(
            "java/generateConstructors",
            JavaLanguageServer::generate_constructors,
        )
        .custom_method(
            "java/checkToStringStatus",
            JavaLanguageServer::check_to_string_status,
        )
        .custom_method(
            "java/generateToString",
            JavaLanguageServer::generate_to_string,
        )
        .custom_method(
            "java/checkHashCodeEqualsStatus",
            JavaLanguageServer::check_hash_code_equals_status,
        )
        .custom_method(
            "java/generateHashCodeEquals",
            JavaLanguageServer::generate_hash_code_equals,
        )
        .custom_method(
            "java/checkDelegateMethodsStatus",
            JavaLanguageServer::check_delegate_methods_status,
        )
        .custom_method(
            "java/generateDelegateMethods",
            JavaLanguageServer::generate_delegate_methods,
        )
        .custom_method(
            "java/listOverridableMethods",
            JavaLanguageServer::list_overridable_methods,
        )
        .custom_method(
            "java/addOverridableMethods",
            JavaLanguageServer::add_overridable_methods,
        )
        .custom_method("java/validateDocument", JavaLanguageServer::validate_document)
        .custom_method("java/findLinks", JavaLanguageServer::find_links)
        .custom_method("java/searchSymbols", JavaLanguageServer::search_symbols)
        .custom_method("java/buildWorkspace", JavaLanguageServer::build_workspace)
        .custom_method("java/buildProjects", JavaLanguageServer::build_projects)
        .custom_method(
            "java/projectConfigurationUpdate",
            JavaLanguageServer::project_configuration_update,
        )
        .custom_method(
            "java/projectConfigurationsUpdate",
            JavaLanguageServer::project_configurations_update,
        )
        .finish();
    let service = features::type_hierarchy_transport::TypeHierarchyTransport::new(ordering::Ordered::new(lenient_uri::LenientUri::new(
        features::init::InitializeResultRewrite::new(features::jshell::JshellService::new(correction::snippet_response::SnippetResponseRewrite::new(
            features::completion::CompletionService::new(service),
        ))),
    )));
    // `ConnectionStreamFactory`: with `CLIENT_PORT` set the server connects to that port of the
    // client (`CLIENT_HOST`, default localhost) instead of using stdio.
    match std::env::var("CLIENT_PORT") {
        Ok(port) => {
            let port: u16 = match port.parse() {
                Ok(p) if p >= 1 => p,
                _ => {
                    eprintln!("The port must be an integer between 1 and 65535. It was: '{port}'.");
                    std::process::exit(1);
                }
            };
            let host = std::env::var("CLIENT_HOST").unwrap_or_else(|_| "localhost".to_owned());
            let stream = match tokio::net::TcpStream::connect((host.as_str(), port)).await {
                Ok(s) => s,
                Err(error) => {
                    eprintln!("Unable to connect to the client at {host}:{port}: {error}");
                    std::process::exit(1);
                }
            };
            let (read, write) = tokio::io::split(stream);
            Server::new(read, write, socket).serve(service).await;
        }
        Err(_) => {
            #[cfg(unix)]
            if let Some((input, output)) = stdio_pipes() {
                return Server::new(input, output, socket).serve(service).await;
            }
            Server::new(stdin, stdout, socket).serve(service).await
        }
    }
}

/// Standard input and output as pipes registered with the reactor, when both
/// are pipes (how editors start a language server).
///
/// `tokio::io::stdin()` and `stdout()` hand every read and write to a blocking
/// thread, so each message costs two more thread wake-ups than the socket to
/// the client needs; on a pipe the reactor can wait for the data itself.
/// `JDTLS_BLOCKING_STDIO` keeps the blocking handles.
#[cfg(unix)]
fn stdio_pipes() -> Option<(tokio::net::unix::pipe::Receiver, tokio::net::unix::pipe::Sender)> {
    use std::os::fd::AsFd;
    use tokio::net::unix::pipe::{Receiver, Sender};
    if std::env::var_os("JDTLS_BLOCKING_STDIO").is_some() {
        return None;
    }
    let input = std::io::stdin().as_fd().try_clone_to_owned().ok()?;
    let output = std::io::stdout().as_fd().try_clone_to_owned().ok()?;
    // Fails for anything but a pipe open for reading; nothing is changed then.
    let receiver = Receiver::from_owned_fd(input).ok()?;
    match Sender::from_owned_fd(output) {
        Ok(sender) => Some((receiver, sender)),
        Err(_) => {
            // The input is non-blocking by now: the blocking handle expects otherwise.
            let _ = receiver.into_blocking_fd();
            None
        }
    }
}
