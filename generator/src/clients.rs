//! The clients: one per service, with one async method per RPC, sent as its
//! `google.api.http` binding with proto3's JSON mapping through the core
//! crate.
//!
//! A method answering with a long-running operation returns an
//! `Operation` of the result its `operation_info` names. A list method
//! (AIP-158) also gets an `all_...` method streaming every page. A method
//! with a `request_id` gets one filled in when it is empty, so that it is
//! safe to retry. A method answering with a `google.api.HttpBody`, a file
//! rather than JSON, returns the core crate's `HttpBody`: the file's bytes
//! and media type, as the server sent them. A path variable's field goes
//! through the service's `relative_name`, which also takes a full resource
//! name of the service of the type the field refers to (see
//! `services::Resources::path_services`): the request then carries the
//! relative name, in its path and in its body alike.
//!
//! A method with `additional_bindings` is sent as the first of its
//! bindings, in declared order, whose path variables the request sets in
//! the form their patterns give; one without variables, only when the
//! request sets none of those the others have. A request none of them
//! takes is refused before anything is sent.

use std::fmt::Write as _;

use anyhow::{Context as _, Result, bail, ensure};
use prost_reflect::{
    DescriptorPool, DynamicMessage, FieldDescriptor, Kind, MessageDescriptor, MethodDescriptor,
    ServiceDescriptor, Value,
};

use crate::docs::{self, Comments};
use crate::names;
use crate::services::Resources;

/// The services that answer only at their regionless host: the API's
/// global services.
const GLOBAL_SERVICES: &[&str] = &[
    "iam",
    "resourcemanager",
    "location",
    "billing",
    "support",
    "dns",
    "sts",
];

/// The services that authenticate no caller: their calls are sent without
/// the client's credentials, so that they work with none. An entry is a
/// host's shortcode, for every service at that host, or the shortcode and
/// one service's name, such as `billing.LegalDocumentService`, for that
/// service alone. The security token service's request carries its own
/// proof, the token it exchanges; the legal documents are public.
const UNAUTHENTICATED_SERVICES: &[&str] = &["sts", "billing.LegalDocumentService"];

const OPERATION: &str = "google.longrunning.Operation";
const EMPTY: &str = "google.protobuf.Empty";
const HTTP_BODY: &str = "google.api.HttpBody";

/// Where the generated code of one package finds the rest.
pub struct Generation<'a> {
    pub pool: &'a DescriptorPool,
    /// The API's resource types, for the services a path field takes.
    pub resources: &'a Resources,
    pub comments: &'a Comments,
    /// The proto package, such as `origincloud.pvs.v1beta1`.
    pub package: &'a str,
    /// The path of the core crate: `crate` in it, `::origincloud_core`
    /// elsewhere.
    pub core: &'a str,
}

impl Generation<'_> {
    /// The Rust path of a message or enum, from the package's module.
    pub fn rust_type(&self, full_name: &str) -> Result<String> {
        let core = self.core;
        if full_name == OPERATION {
            return Ok(format!("{core}::longrunning::Operation"));
        }
        if full_name == HTTP_BODY {
            return Ok(format!("{core}::HttpBody"));
        }
        if full_name
            .strip_prefix(self.package)
            .is_some_and(|rest| rest.starts_with('.'))
        {
            return Ok(names::relative_type_path(self.package, full_name));
        }
        if let Some(name) = full_name.strip_prefix("google.protobuf.") {
            return Ok(format!("{core}::protobuf::{}", names::upper_camel(name)));
        }
        if let Some(name) = full_name.strip_prefix("google.type.") {
            return Ok(format!("{core}::types::{}", names::upper_camel(name)));
        }
        if let Some(rest) = full_name.strip_prefix("origincloud.longrunning.") {
            let (version, _) = rest.split_once('.').context("a type outside a version")?;
            let package = format!("origincloud.longrunning.{version}");
            return Ok(format!(
                "{core}::longrunning::{version}::{}",
                names::relative_type_path(&package, full_name)
            ));
        }
        bail!(
            "{full_name} is in a package {} can't refer to",
            self.package
        )
    }
}

/// The client code of every service of the package's files.
pub fn generate(cx: &Generation<'_>) -> Result<String> {
    let mut out = String::new();
    let mut files: Vec<_> = cx
        .pool
        .files()
        .filter(|f| f.package_name() == cx.package)
        .collect();
    files.sort_by(|a, b| a.name().cmp(b.name()));
    for file in files {
        for service in file.services() {
            generate_service(cx, &service, &mut out)
                .with_context(|| service.full_name().to_owned())?;
        }
    }
    Ok(out)
}

fn generate_service(cx: &Generation<'_>, s: &ServiceDescriptor, out: &mut String) -> Result<()> {
    let core = cx.core;
    let client = format!(
        "{}Client",
        s.name().strip_suffix("Service").unwrap_or(s.name())
    );
    let file = s.parent_file();

    out.push_str(&docs::line(&format!("Calls `{}`.", s.name())));
    let comment = cx.comments.leading(file.name(), s.path());
    if !comment.is_empty() {
        out.push_str(&docs::line(""));
        out.push_str(&docs::attributes(comment));
    }
    writeln!(out, "#[derive(Clone, Debug)]")?;
    writeln!(out, "pub struct {client} {{ service: {core}::Service }}")?;
    writeln!(out, "impl {client} {{")?;

    let host = default_host(cx.pool, s);
    if let Some(host) = host {
        let shortcode = host.split('.').next().unwrap_or_default();
        let regional = regional(shortcode);
        out.push_str(&docs::line(&format!(
            "Returns a client of `{}` that sends its calls through `client`.",
            s.name()
        )));
        writeln!(
            out,
            "pub fn new(client: &{core}::Client) -> Self {{ Self {{ service: client.service({shortcode:?}, {regional}) }} }}"
        )?;
        out.push_str(&docs::line(
            "The endpoint the client sends its calls to, which also serves the operations its methods answer with.",
        ));
        writeln!(
            out,
            "pub fn service(&self) -> &{core}::Service {{ &self.service }}"
        )?;
    } else {
        out.push_str(&docs::line(&format!(
            "Returns a client of `{}` at `service`, the endpoint of another service's client: every service serves it at its own host.",
            s.name()
        )));
        writeln!(
            out,
            "pub fn new(service: &{core}::Service) -> Self {{ Self {{ service: service.clone() }} }}"
        )?;
    }
    let link = core.trim_start_matches("::");
    out.push_str(&docs::line(&format!(
        "The same client, whose calls are sent as `options` says instead of as the [`Client`]({link}::Client)'s settings do, such as a mutation that must not be sent twice: `.with_options(CallOptions::new().max_attempts(1))`. See [`CallOptions`]({link}::CallOptions)."
    )));
    writeln!(
        out,
        "pub fn with_options(&self, options: {core}::CallOptions) -> Self {{ Self {{ service: self.service.with_options(options) }} }}"
    )?;

    let pagers = pager_names(s)?;
    for m in s.methods() {
        generate_method(cx, &m, out).with_context(|| m.name().to_owned())?;
        if let Some(items) = list_items(&m) {
            generate_all(cx, &m, &items, &pagers[m.name()], out)?;
        }
    }
    writeln!(out, "}}")?;
    Ok(())
}

/// Whether the service with this shortcode also answers at its region's
/// front door: every one but the global services.
fn regional(shortcode: &str) -> bool {
    !GLOBAL_SERVICES.contains(&shortcode)
}

/// Whether the service's calls are sent with the client's credentials:
/// every one's but the unauthenticated services'.
fn authenticated(pool: &DescriptorPool, s: &ServiceDescriptor) -> bool {
    default_host(pool, s).is_none_or(|host| {
        let shortcode = host.split('.').next().unwrap_or_default();
        let service = format!("{shortcode}.{}", s.name());
        !UNAUTHENTICATED_SERVICES
            .iter()
            .any(|entry| *entry == shortcode || *entry == service)
    })
}

fn default_host(pool: &DescriptorPool, s: &ServiceDescriptor) -> Option<String> {
    let ext = pool.get_extension_by_name("google.api.default_host")?;
    let options = s.options();
    if !options.has_extension(&ext) {
        return None;
    }
    options.get_extension(&ext).as_str().map(str::to_owned)
}

/// The message an operation's result is, for a method answering with a
/// long-running operation.
pub fn operation_result(pool: &DescriptorPool, m: &MethodDescriptor) -> Option<MessageDescriptor> {
    if m.output().full_name() != OPERATION {
        return None;
    }
    let info = message_extension(pool, &m.options(), "google.longrunning.operation_info")?;
    let name = info
        .get_field_by_name("response_type")?
        .as_str()?
        .to_owned();
    let name = if name.contains('.') {
        name
    } else {
        format!("{}.{name}", m.parent_file().package_name())
    };
    pool.get_message_by_name(&name)
}

pub fn message_extension(
    pool: &DescriptorPool,
    options: &DynamicMessage,
    name: &str,
) -> Option<DynamicMessage> {
    let ext = pool.get_extension_by_name(name)?;
    if !options.has_extension(&ext) {
        return None;
    }
    match options.get_extension(&ext).into_owned() {
        Value::Message(m) => Some(m),
        _ => None,
    }
}

/// One `google.api.HttpRule` of a method: its primary binding or one of
/// its `additional_bindings`.
struct Binding {
    verb: &'static str,
    segments: Vec<Segment>,
    /// The `body`: empty, `*` or a field of the request.
    body: String,
}

impl Binding {
    /// Its path variables: the fields each binds, and its pattern.
    fn variables(&self) -> impl Iterator<Item = (&[FieldDescriptor], &str)> {
        self.segments.iter().filter_map(|s| match s {
            Segment::Variable { fields, pattern } => Some((fields.as_slice(), pattern.as_str())),
            Segment::Literal(_) => None,
        })
    }
}

/// The bindings of a method's rule, in declared order, the primary first.
fn bindings(input: &MessageDescriptor, rule: &DynamicMessage) -> Result<Vec<Binding>> {
    let one = |rule: &DynamicMessage| -> Result<Binding> {
        let (verb, template) = binding(rule)?;
        Ok(Binding {
            verb,
            segments: parse_template(input, &template)?,
            body: rule
                .get_field_by_name("body")
                .and_then(|b| b.as_str().map(str::to_owned))
                .unwrap_or_default(),
        })
    };
    let mut all = vec![one(rule)?];
    if let Some(Value::List(more)) = rule.get_field_by_name("additional_bindings").as_deref() {
        for additional in more {
            let additional = additional
                .as_message()
                .context("an additional binding isn't a google.api.HttpRule")?;
            if let Some(Value::List(nested)) = additional
                .get_field_by_name("additional_bindings")
                .as_deref()
            {
                ensure!(
                    nested.is_empty(),
                    "additional_bindings can't be nested (google.api.http)"
                );
            }
            all.push(one(additional)?);
        }
    }
    Ok(all)
}

/// A piece of a path template: a literal, or a variable binding a field.
enum Segment {
    Literal(String),
    Variable {
        fields: Vec<FieldDescriptor>,
        pattern: String,
    },
}

fn generate_method(cx: &Generation<'_>, m: &MethodDescriptor, out: &mut String) -> Result<()> {
    ensure!(
        !m.is_client_streaming() && !m.is_server_streaming(),
        "streaming methods aren't supported"
    );
    let core = cx.core;
    let rule = message_extension(cx.pool, &m.options(), "google.api.http")
        .context("no google.api.http binding")?;
    let bindings = bindings(&m.input(), &rule)?;
    ensure!(
        m.input().full_name() != HTTP_BODY,
        "a request that is a google.api.HttpBody, a file sent as it is, isn't supported"
    );
    let http_body = m.output().full_name() == HTTP_BODY;

    let input = cx.rust_type(m.input().full_name())?;
    let result = operation_result(cx.pool, m);
    if m.output().full_name() == OPERATION && result.is_none() && !is_operation_service(m) {
        bail!("it answers with an operation but names no operation_info response_type");
    }
    let output = match &result {
        Some(r) => format!("{core}::Operation<{}>", cx.rust_type(r.full_name())?),
        None => cx.rust_type(m.output().full_name())?,
    };

    let name = names::snake(m.name());
    let comment = cx.comments.leading(m.parent_file().name(), m.path());
    if comment.is_empty() {
        out.push_str(&docs::line(&format!("Calls `{}`.", m.name())));
    } else {
        out.push_str(&docs::attributes(comment));
    }
    let link = core.trim_start_matches("::");
    if http_body {
        out.push_str(&docs::line(""));
        out.push_str(&docs::line(&format!(
            "It answers with the file itself, not JSON: an [`HttpBody`]({link}::HttpBody) with the file's bytes and media type."
        )));
    }
    if let Some(r) = &result {
        out.push_str(&docs::line(""));
        if r.full_name() == EMPTY {
            out.push_str(&docs::line(&format!(
                "It answers with an operation to wait on, which has no result: [`Operation::wait`]({link}::Operation::wait) returns once the change is done."
            )));
        } else {
            out.push_str(&docs::line(&format!(
                "It answers with an operation to wait on: [`Operation::wait`]({link}::Operation::wait) returns the [`{}`] once the change is done.",
                cx.rust_type(r.full_name())?
            )));
        }
    }

    let request_id = m
        .input()
        .get_field_by_name("request_id")
        .filter(|f| f.kind() == Kind::String && !f.is_list());
    // A path field given as a full name is set to its relative name, so
    // that the body carries what the path does.
    let has_variables = bindings.iter().any(|b| b.variables().next().is_some());
    let mutable = if request_id.is_some() || has_variables {
        "mut request"
    } else {
        "request"
    };
    writeln!(
        out,
        "pub async fn {name}(&self, {mutable}: {input}) -> ::core::result::Result<{output}, {core}::Error> {{"
    )?;
    if let Some(field) = &request_id {
        let f = names::snake(field.name());
        writeln!(
            out,
            "if request.{f}.is_empty() {{ request.{f} = {core}::new_request_id(); }}"
        )?;
    }

    match bindings.as_slice() {
        [only] => {
            for (variable, (fields, pattern)) in only.variables().enumerate() {
                relative_name(cx, fields, &format!("n{variable}"), out)?;
                writeln!(
                    out,
                    "let p{variable} = {core}::path_value({:?}, &n{variable}, {pattern:?})?;",
                    json_path(fields)
                )?;
                writeln!(out, "{}", field_assign(fields, &format!("n{variable}")))?;
            }
            let call = generate_call(cx, m, only, request_id.is_some(), out)?;
            writeln!(out, "let call = {call};")?;
        }
        several => generate_choice(cx, m, several, request_id.is_some(), out)?,
    }
    match &result {
        Some(r) => {
            writeln!(out, "let operation = self.service.call(call).await?;")?;
            writeln!(
                out,
                "Ok({core}::Operation::new(self.service.clone(), operation, {:?}))",
                r.full_name()
            )?;
        }
        None if http_body => writeln!(out, "self.service.call_http_body(call).await")?,
        None => writeln!(out, "self.service.call(call).await")?,
    }
    writeln!(out, "}}")?;
    Ok(())
}

/// The statement taking the relative name of a path field of `request`
/// into the variable `into`.
fn relative_name(
    cx: &Generation<'_>,
    fields: &[FieldDescriptor],
    into: &str,
    out: &mut String,
) -> Result<()> {
    let last = fields
        .last()
        .expect("resolve_field returns at least one field");
    let services = cx.resources.path_services(cx.pool, last)?;
    writeln!(
        out,
        "let {into} = self.service.relative_name({:?}, {}, &{services:?})?;",
        json_path(fields),
        field_access(fields)
    )?;
    Ok(())
}

/// The `let call = ...` of a method with several bindings: that of the
/// first one whose path the request fills, and an error when none does.
fn generate_choice(
    cx: &Generation<'_>,
    m: &MethodDescriptor,
    bindings: &[Binding],
    has_request_id: bool,
    out: &mut String,
) -> Result<()> {
    let core = cx.core;
    // The fields any binding puts in its path, each once, with the
    // patterns they accept, in declared order.
    let mut path_fields: Vec<(&[FieldDescriptor], Vec<&str>)> = Vec::new();
    for (fields, pattern) in bindings.iter().flat_map(Binding::variables) {
        let path = json_path(fields);
        match path_fields.iter_mut().find(|(f, _)| json_path(f) == path) {
            Some((_, patterns)) => {
                if !patterns.contains(&pattern) {
                    patterns.push(pattern);
                }
            }
            None => path_fields.push((fields, vec![pattern])),
        }
    }
    // Every one is made relative before choosing, as the patterns are of
    // relative names.
    for (fields, _) in &path_fields {
        relative_name(cx, fields, "name", out)?;
        writeln!(out, "{}", field_assign(fields, "name"))?;
    }

    out.push_str("let call = ");
    for binding in bindings {
        let (values, matches): (Vec<String>, Vec<String>) = binding
            .variables()
            .enumerate()
            .map(|(i, (fields, pattern))| {
                (
                    format!("Ok(p{i})"),
                    format!(
                        "{core}::path_value({:?}, {}, {pattern:?})",
                        json_path(fields),
                        field_access(fields)
                    ),
                )
            })
            .unzip();
        let condition = match (values.as_slice(), matches.as_slice()) {
            // Without variables: only when the others' are all empty.
            ([], _) if path_fields.is_empty() => "true".to_owned(),
            ([], _) => path_fields
                .iter()
                .map(|(fields, _)| {
                    format!(
                        "{}.is_empty()",
                        field_access(fields).trim_start_matches('&')
                    )
                })
                .collect::<Vec<_>>()
                .join(" && "),
            ([value], [matched]) => format!("let {value} = {matched}"),
            _ => format!("let ({}) = ({})", values.join(", "), matches.join(", ")),
        };
        writeln!(out, "if {condition} {{")?;
        let call = generate_call(cx, m, binding, has_request_id, out)?;
        writeln!(out, "{call}")?;
        out.push_str("} else ");
    }
    let refused: Vec<String> = path_fields
        .iter()
        .map(|(fields, patterns)| {
            format!(
                "({:?}, {}, &{patterns:?}[..])",
                json_path(fields),
                field_access(fields)
            )
        })
        .collect();
    writeln!(
        out,
        "{{ return Err({core}::no_binding(&[{}])); }};",
        refused.join(", ")
    )?;
    Ok(())
}

/// The statements preparing one binding's call, whose path variables are in
/// `p0`, `p1`, ..., and the expression of the call.
fn generate_call(
    cx: &Generation<'_>,
    m: &MethodDescriptor,
    binding: &Binding,
    has_request_id: bool,
    out: &mut String,
) -> Result<String> {
    let core = cx.core;
    let verb = binding.verb;
    let mut path = String::new();
    let mut bound = Vec::new();
    for segment in &binding.segments {
        match segment {
            Segment::Literal(literal) => {
                path.push_str(&literal.replace('{', "{{").replace('}', "}}"))
            }
            Segment::Variable { fields, .. } => {
                write!(path, "{{p{}}}", bound.len())?;
                bound.push(json_path(fields));
            }
        }
    }
    let path = if bound.is_empty() {
        format!(
            "::std::string::String::from({:?})",
            path.replace("{{", "{").replace("}}", "}")
        )
    } else {
        format!("format!({path:?})")
    };
    let mut call = format!("{core}::Request::new({core}::Method::{verb}, {path})");
    match binding.body.as_str() {
        "*" => {
            writeln!(out, "let body = {core}::json_body(&request)?;")?;
            call.push_str(".with_body(body)");
        }
        body => {
            let mut skip = bound;
            if !body.is_empty() {
                let field = m.input().get_field_by_name(body).with_context(|| {
                    format!("the body field {body} isn't a field of the request")
                })?;
                ensure!(
                    matches!(field.kind(), Kind::Message(_)) && !field.is_list() && !field.is_map(),
                    "the body field {body} isn't a message"
                );
                writeln!(
                    out,
                    "let body = {core}::json_body(request.{}.as_ref().unwrap_or(&::core::default::Default::default()))?;",
                    names::snake(field.name())
                )?;
                call.push_str(".with_body(body)");
                skip.push(field.json_name().to_owned());
            }
            writeln!(out, "let query = {core}::query(&request, &{skip:?})?;")?;
            call.push_str(".with_query(query)");
        }
    }
    if verb == "GET" || has_request_id || declared_idempotent(m) {
        call.push_str(".idempotent()");
    }
    if !authenticated(cx.pool, m.parent_service()) {
        call.push_str(".unauthenticated()");
    }
    Ok(call)
}

/// The JSON path of a path of fields, such as `role.name`.
fn json_path(fields: &[FieldDescriptor]) -> String {
    fields
        .iter()
        .map(|f| f.json_name())
        .collect::<Vec<_>>()
        .join(".")
}

/// Whether m is one of the methods reading operations themselves, which
/// answer with an operation without starting one.
/// Whether the API declares the method safe to repeat with
/// `option idempotency_level`, as a read that isn't a GET (WaitOperation)
/// does.
fn declared_idempotent(m: &MethodDescriptor) -> bool {
    use prost_types::method_options::IdempotencyLevel;
    m.method_descriptor_proto()
        .options
        .as_ref()
        .is_some_and(|o| o.idempotency_level() != IdempotencyLevel::IdempotencyUnknown)
}

fn is_operation_service(m: &MethodDescriptor) -> bool {
    m.parent_service().name() == "OperationService"
}

/// A list method (AIP-158): its request takes a page token, and its
/// response carries the next one and one repeated field of messages.
fn list_items(m: &MethodDescriptor) -> Option<FieldDescriptor> {
    m.input().get_field_by_name("page_token")?;
    m.output().get_field_by_name("next_page_token")?;
    let output = m.output();
    let mut items = output
        .fields()
        .filter(|f| f.is_list() && matches!(f.kind(), Kind::Message(_)));
    let first = items.next()?;
    items.next().is_none().then_some(first)
}

/// The name of each list method's `all_...` method in the service: after
/// its repeated field, `all_volumes` for `ListVolumes`. Where two list
/// methods' fields share a name, as a resource's and its revisions' do
/// (AIP-162: both list the resource itself), each of them is named after
/// its method instead, `all_launch_template_versions` for
/// `ListLaunchTemplateVersions`; a method named after its field keeps the
/// name it had.
fn pager_names(s: &ServiceDescriptor) -> Result<std::collections::HashMap<String, String>> {
    let lists: Vec<(String, String)> = s
        .methods()
        .filter_map(|m| {
            list_items(&m).map(|items| (m.name().to_owned(), items.name().to_lowercase()))
        })
        .collect();
    let mut names = std::collections::HashMap::new();
    let mut taken = std::collections::HashSet::new();
    for (method, field) in &lists {
        let shared = lists.iter().filter(|(_, f)| f == field).count() > 1;
        let base = if shared {
            heck::ToSnakeCase::to_snake_case(method.strip_prefix("List").unwrap_or(method))
        } else {
            field.clone()
        };
        let name = format!("all_{base}");
        ensure!(
            taken.insert(name.clone()),
            "{}: two list methods' pagers are both named {name}",
            s.name()
        );
        names.insert(method.clone(), name);
    }
    Ok(names)
}

fn generate_all(
    cx: &Generation<'_>,
    m: &MethodDescriptor,
    items: &FieldDescriptor,
    name: &str,
    out: &mut String,
) -> Result<()> {
    let core = cx.core;
    let Kind::Message(item) = items.kind() else {
        unreachable!("list_items returns message fields");
    };
    let item = cx.rust_type(item.full_name())?;
    let input = cx.rust_type(m.input().full_name())?;
    let list = names::snake(m.name());
    let field = names::snake(items.name());
    out.push_str(&docs::line(&format!(
        "Returns everything [`{list}`](Self::{list}) lists from `request`'s page on, fetching the next page as the stream reaches it. A page that fails ends the stream with its error."
    )));
    writeln!(
        out,
        "pub fn {name}(&self, request: {input}) -> {core}::Pages<{item}> {{"
    )?;
    writeln!(out, "let client = self.clone();")?;
    writeln!(
        out,
        "{core}::Pages::new(request, move |request: {input}| {{ let client = client.clone(); async move {{ let page = client.{list}(request).await?; Ok((page.{field}, page.next_page_token)) }} }}, |request: &mut {input}, token: ::std::string::String| request.page_token = token)"
    )?;
    writeln!(out, "}}")?;
    Ok(())
}

fn binding(rule: &DynamicMessage) -> Result<(&'static str, String)> {
    for (field, verb) in [
        ("get", "GET"),
        ("post", "POST"),
        ("put", "PUT"),
        ("patch", "PATCH"),
        ("delete", "DELETE"),
    ] {
        if rule.has_field_by_name(field) {
            let template = rule
                .get_field_by_name(field)
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            ensure!(!template.is_empty(), "the binding has no path");
            return Ok((verb, template));
        }
    }
    bail!("only get, post, put, patch and delete bindings are supported")
}

/// Splits a path template, such as
/// `/v1beta1/{name=projects/*/zones/*/volumes/*}:wait`, into literals and
/// the fields its variables bind.
fn parse_template(input: &MessageDescriptor, template: &str) -> Result<Vec<Segment>> {
    let mut segments = Vec::new();
    let mut rest = template;
    while !rest.is_empty() {
        let Some(open) = rest.find('{') else {
            segments.push(Segment::Literal(rest.to_owned()));
            break;
        };
        if open > 0 {
            segments.push(Segment::Literal(rest[..open].to_owned()));
        }
        let close = rest[open..]
            .find('}')
            .map(|i| i + open)
            .with_context(|| format!("unbalanced braces in {template}"))?;
        let variable = &rest[open + 1..close];
        let (name, pattern) = variable.split_once('=').unwrap_or((variable, "*"));
        ensure!(!pattern.contains("**"), "{template}: ** isn't supported");
        segments.push(Segment::Variable {
            fields: resolve_field(input, name)?,
            pattern: pattern.to_owned(),
        });
        rest = &rest[close + 1..];
    }
    Ok(segments)
}

/// The fields a dotted path names, ending in a string field.
fn resolve_field(message: &MessageDescriptor, path: &str) -> Result<Vec<FieldDescriptor>> {
    let mut fields: Vec<FieldDescriptor> = Vec::new();
    let mut current = message.clone();
    for (i, name) in path.split('.').enumerate() {
        if i > 0 {
            let Kind::Message(next) = fields[i - 1].kind() else {
                bail!("the path variable {path} goes through a field that isn't a message");
            };
            current = next;
        }
        let field = current
            .get_field_by_name(name)
            .with_context(|| format!("the path variable {path} isn't a field"))?;
        fields.push(field);
    }
    let last = fields.last().context("an empty path variable")?;
    ensure!(
        last.kind() == Kind::String && !last.is_list(),
        "the path variable {path} isn't a string field"
    );
    Ok(fields)
}

/// The statement setting a path of fields of `request` to `value`, a
/// `String`; nothing when a message on the way is unset, which only an
/// empty value, refused before, can come from.
fn field_assign(fields: &[FieldDescriptor], value: &str) -> String {
    let names: Vec<String> = fields.iter().map(|f| names::snake(f.name())).collect();
    match names.as_slice() {
        [only] => format!("request.{only} = {value};"),
        [first, middle @ .., last] => {
            let mut expr = format!("request.{first}.as_mut()");
            for m in middle {
                write!(expr, ".and_then(|m| m.{m}.as_mut())").expect("writing to a string");
            }
            format!("if let Some(m) = {expr} {{ m.{last} = {value}; }}")
        }
        [] => unreachable!("resolve_field returns at least one field"),
    }
}

/// The expression reading a path of fields from `request`, as a `&str`.
fn field_access(fields: &[FieldDescriptor]) -> String {
    let names: Vec<String> = fields.iter().map(|f| names::snake(f.name())).collect();
    match names.as_slice() {
        [only] => format!("&request.{only}"),
        [first, middle @ .., last] => {
            let mut expr = format!("request.{first}.as_ref()");
            for m in middle {
                write!(expr, ".and_then(|m| m.{m}.as_ref())").expect("writing to a string");
            }
            write!(expr, ".map_or(\"\", |m| m.{last}.as_str())").expect("writing to a string");
            expr
        }
        [] => unreachable!("resolve_field returns at least one field"),
    }
}

#[cfg(test)]
mod tests {

    use protox::file::{ChainFileResolver, GoogleFileResolver};

    use super::*;
    use crate::MemoryResolver;

    const SCRATCH: &str = r#"
        syntax = "proto3";
        package origincloud.scratch.v1;
        message Request { string name = 1; }
        message Response {}
        service Scratch {
          rpc Wait(Request) returns (Response) { option idempotency_level = NO_SIDE_EFFECTS; }
          rpc Set(Request) returns (Response) { option idempotency_level = IDEMPOTENT; }
          rpc Change(Request) returns (Response);
        }
    "#;

    /// google.api.default_host as googleapis defines it.
    const CLIENT: &str = r#"
        syntax = "proto3";
        package google.api;
        import "google/protobuf/descriptor.proto";
        extend google.protobuf.ServiceOptions { string default_host = 1049; }
    "#;

    const HOSTS: &str = r#"
        syntax = "proto3";
        package origincloud.scratch.v1;
        import "google/api/client.proto";
        message Request {}
        service LegalDocumentService {
          option (google.api.default_host) = "billing.origincloudapis.eu";
          rpc Get(Request) returns (Request);
        }
        service BillingAccountService {
          option (google.api.default_host) = "billing.origincloudapis.eu";
          rpc Get(Request) returns (Request);
        }
        service SecurityTokenService {
          option (google.api.default_host) = "sts.origincloudapis.eu";
          rpc Get(Request) returns (Request);
        }
        service VolumeService {
          option (google.api.default_host) = "pvs.origincloudapis.eu";
          rpc Get(Request) returns (Request);
        }
        service OperationService {
          rpc Get(Request) returns (Request);
        }
    "#;

    fn pool(files: &[(&str, &str)]) -> DescriptorPool {
        let sources = files
            .iter()
            .map(|(name, source)| ((*name).to_owned(), (*source).to_owned()))
            .collect();
        let mut resolver = ChainFileResolver::new();
        resolver.add(MemoryResolver(sources));
        resolver.add(GoogleFileResolver::new());
        let mut compiler = protox::Compiler::with_file_resolver(resolver);
        let names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
        compiler
            .open_files(names)
            .expect("the scratch protos compile");
        compiler.descriptor_pool()
    }

    /// google.api.http as googleapis defines it, with the fields read here.
    const HTTP: &str = r#"
        syntax = "proto3";
        package google.api;
        import "google/protobuf/descriptor.proto";
        message HttpRule {
          oneof pattern {
            string get = 2;
            string put = 3;
            string post = 4;
            string delete = 5;
            string patch = 6;
          }
          string body = 7;
          repeated HttpRule additional_bindings = 11;
        }
        extend google.protobuf.MethodOptions { HttpRule http = 72295728; }
    "#;

    /// The client of a service with the methods `methods`.
    fn client_of(methods: &str) -> Result<String> {
        let roles = format!(
            r#"
            syntax = "proto3";
            package origincloud.scratch.v1;
            import "google/api/annotations.proto";
            message Role {{ string name = 1; }}
            message GetRoleRequest {{ string name = 1; }}
            message ListRolesRequest {{ string parent = 1; bool show_deleted = 2; }}
            message ListRolesResponse {{ repeated Role roles = 1; }}
            service RoleService {{ {methods} }}
            "#
        );
        let pool = pool(&[
            ("google/api/annotations.proto", HTTP),
            ("roles.proto", &roles),
        ]);
        generate(&Generation {
            pool: &pool,
            resources: &Resources::index(&pool)?,
            comments: &Comments::default(),
            package: "origincloud.scratch.v1",
            core: "::origincloud_core",
        })
    }

    /// Each of `parts` is in `code`, in this order.
    fn assert_in_order(code: &str, parts: &[&str]) {
        let mut rest = code;
        for part in parts {
            let at = rest
                .find(part)
                .unwrap_or_else(|| panic!("{part:?} is missing, or out of order, in:\n{code}"));
            rest = &rest[at + part.len()..];
        }
    }

    #[test]
    fn a_method_takes_the_first_binding_its_request_fills() {
        let code = client_of(
            r#"
            rpc GetRole(GetRoleRequest) returns (Role) {
              option (google.api.http) = {
                get: "/v1/{name=roles/*}"
                additional_bindings { get: "/v1/{name=organizations/*/roles/*}" }
                additional_bindings { get: "/v1/{name=projects/*/roles/*}" }
              };
            }
            "#,
        )
        .unwrap();
        assert_in_order(
            &code,
            &[
                r#"if let Ok(p0) = ::origincloud_core::path_value("name", &request.name, "roles/*")"#,
                r#"else if let Ok(p0) = ::origincloud_core::path_value("name", &request.name, "organizations/*/roles/*")"#,
                r#"else if let Ok(p0) = ::origincloud_core::path_value("name", &request.name, "projects/*/roles/*")"#,
                r#"::origincloud_core::no_binding(&[("name", &request.name, &["roles/*", "organizations/*/roles/*", "projects/*/roles/*"][..])])"#,
            ],
        );
    }

    #[test]
    fn a_binding_without_variables_takes_a_request_without_the_others_fields() {
        let code = client_of(
            r#"
            rpc ListRoles(ListRolesRequest) returns (ListRolesResponse) {
              option (google.api.http) = {
                get: "/v1/roles"
                additional_bindings { get: "/v1/{parent=organizations/*}/roles" }
                additional_bindings { get: "/v1/{parent=projects/*}/roles" }
              };
            }
            "#,
        )
        .unwrap();
        assert_in_order(
            &code,
            &[
                "if request.parent.is_empty() {",
                r#"String::from("/v1/roles")"#,
                r#""organizations/*")"#,
                r#"format!("/v1/{p0}/roles")"#,
                r#""projects/*")"#,
                r#"&["organizations/*", "projects/*"][..]"#,
            ],
        );
    }

    #[test]
    fn each_binding_has_its_own_verb_and_body() {
        let code = client_of(
            r#"
            rpc UndeleteRole(GetRoleRequest) returns (Role) {
              option (google.api.http) = {
                post: "/v1/{name=roles/*}:undelete"
                body: "*"
                additional_bindings { get: "/v1/{name=projects/*/roles/*}" }
              };
            }
            "#,
        )
        .unwrap();
        assert_in_order(
            &code,
            &[
                "::origincloud_core::json_body(&request)?",
                "Method::POST",
                ".with_body(body)\n} else",
                r#"::origincloud_core::query(&request, &["name"])?"#,
                "Method::GET",
                ".with_query(query).idempotent()\n} else",
            ],
        );
    }

    #[test]
    fn nested_additional_bindings_are_refused() {
        let refused = client_of(
            r#"
            rpc GetRole(GetRoleRequest) returns (Role) {
              option (google.api.http) = {
                get: "/v1/{name=roles/*}"
                additional_bindings {
                  get: "/v1/{name=projects/*/roles/*}"
                  additional_bindings { get: "/v1/{name=organizations/*/roles/*}" }
                }
              };
            }
            "#,
        )
        .unwrap_err();
        assert!(
            format!("{refused:#}").contains("can't be nested"),
            "{refused:#}"
        );
    }

    /// An unauthenticated entry names a whole host or one service at it:
    /// the legal documents are called without credentials, the billing
    /// host's other services with them.
    #[test]
    fn a_service_or_a_whole_host_can_be_unauthenticated() {
        let pool = pool(&[("google/api/client.proto", CLIENT), ("hosts.proto", HOSTS)]);
        let got: Vec<(String, bool)> = pool
            .services()
            .map(|s| (s.name().to_owned(), authenticated(&pool, &s)))
            .collect();
        assert_eq!(
            got,
            [
                ("LegalDocumentService".to_owned(), false),
                ("BillingAccountService".to_owned(), true),
                ("SecurityTokenService".to_owned(), false),
                ("VolumeService".to_owned(), true),
                ("OperationService".to_owned(), true),
            ]
        );
    }

    #[test]
    fn the_global_services_have_no_regional_host() {
        for global in [
            "iam",
            "resourcemanager",
            "location",
            "billing",
            "support",
            "dns",
            "sts",
        ] {
            assert!(!regional(global), "{global}");
        }
        for zonal in ["pvs", "compute", "network", "observability"] {
            assert!(regional(zonal), "{zonal}");
        }
    }

    #[test]
    fn a_declared_idempotency_level_makes_a_method_repeatable() {
        let pool = pool(&[("scratch.proto", SCRATCH)]);
        let service = pool
            .get_service_by_name("origincloud.scratch.v1.Scratch")
            .expect("the service is in the pool");
        let declared: Vec<(String, bool)> = service
            .methods()
            .map(|m| (m.name().to_owned(), declared_idempotent(&m)))
            .collect();
        assert_eq!(
            declared,
            [
                ("Wait".to_owned(), true),
                ("Set".to_owned(), true),
                ("Change".to_owned(), false)
            ]
        );
    }
}
