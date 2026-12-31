//! 定义影片助手与 DeepSeek Chat Completions 交换的消息和工具类型。

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};

// 建立复用的 HTTP 客户端，对单次请求及响应体读取应用超时，并禁止重定向。
pub(super) fn client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

// 汇集当前对话和工具声明，供发往 DeepSeek 的每轮请求序列化。
#[derive(Serialize)]
pub(super) struct Request<'a> {
    model: &'static str,
    messages: &'a [Message],
    tools: &'a [FunctionTool],
    thinking: Thinking,
    max_tokens: u32,
}

impl<'a> Request<'a> {
    // 使用影片助手固定的模型和输出设置构造本轮请求。
    pub(super) fn new(messages: &'a [Message], tools: &'a [FunctionTool]) -> Self {
        Self {
            model: "deepseek-flash",
            messages,
            tools,
            thinking: Thinking {
                kind: ThinkingKind::Disabled,
            },
            max_tokens: 1200,
        }
    }
}

// 表示 DeepSeek 的思考模式开关，按接口约定嵌套序列化。
#[derive(Serialize)]
struct Thinking {
    #[serde(rename = "type")]
    kind: ThinkingKind,
}

// 当前助手仅使用关闭思考模式的请求。
#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum ThinkingKind {
    Disabled,
}

// 本轮请求只含站点指令、可用的结构化条件与当前用户输入。
#[derive(Serialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub(super) enum Message {
    System { content: String },
    User { content: String },
}

// 接收响应中的候选列表，助手使用首项。
#[derive(Deserialize)]
pub(super) struct Completion {
    pub(super) choices: Vec<Choice>,
}

// 承载一条候选消息，忽略模型返回的统计等附加字段。
#[derive(Deserialize)]
pub(super) struct Choice {
    pub(super) message: AssistantMessage,
}

// 收到的助手消息可选择文本或工具调用，工具调用允许使用 null 正文。
#[derive(Deserialize)]
pub(super) struct AssistantMessage {
    pub(super) content: Option<String>,
    pub(super) tool_calls: Option<Vec<ToolCall>>,
}

// 接收模型选择的函数及调用标识，验证后用于站内调度。
#[derive(Deserialize)]
pub(super) struct ToolCall {
    #[serde(rename = "id")]
    _id: String,
    #[serde(rename = "type")]
    _kind: Option<ToolKind>,
    pub(super) function: FunctionCall,
}

// DeepSeek 把函数实参放在 JSON 字符串里，业务调度按工具名进一步解析。
#[derive(Deserialize)]
pub(super) struct FunctionCall {
    pub(super) name: String,
    pub(super) arguments: String,
}

// 声明或调用的工具类型，目前只支持函数。
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum ToolKind {
    Function,
}

// 向模型声明可用函数，供请求体的 tools 数组使用。
#[derive(Serialize)]
pub(super) struct FunctionTool {
    #[serde(rename = "type")]
    kind: ToolKind,
    function: FunctionDefinition,
}

impl FunctionTool {
    // 按名称、说明和参数表构造一个严格的函数声明。
    fn new(
        name: &'static str,
        description: &'static str,
        properties: impl IntoIterator<Item = (&'static str, Property)>,
        required: &'static [&'static str],
    ) -> Self {
        Self {
            kind: ToolKind::Function,
            function: FunctionDefinition {
                name,
                description,
                parameters: Parameters {
                    kind: SchemaKind::Object,
                    properties: properties
                        .into_iter()
                        .map(|(name, property)| (name, property.into()))
                        .collect(),
                    required,
                    additional_properties: false,
                },
            },
        }
    }
}

// 承载 DeepSeek 函数声明的名称、提示和参数定义。
#[derive(Serialize)]
struct FunctionDefinition {
    name: &'static str,
    description: &'static str,
    parameters: Parameters,
}

// 参数必须是对象，允许的属性和必填项由每个工具单独声明。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Parameters {
    #[serde(rename = "type")]
    kind: SchemaKind,
    properties: BTreeMap<&'static str, SchemaProperty>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    required: &'static [&'static str],
    additional_properties: bool,
}

// 函数参数结构使用 JSON Schema 的 object 类型。
#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum SchemaKind {
    Object,
}

// 描述普通或可清除的字段，使用 JSON Schema 的 anyOf 表示 null 可选值。
#[derive(Serialize)]
#[serde(untagged)]
enum SchemaProperty {
    Typed(Property),
    Nullable {
        #[serde(rename = "anyOf")]
        any_of: [Property; 2],
    },
}

impl From<Property> for SchemaProperty {
    // 普通工具字段保持单一类型，供工具定义构造时使用。
    fn from(property: Property) -> Self {
        Self::Typed(property)
    }
}

// 描述本助手工具用到的参数类型、格式和取值限制。
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Property {
    String {
        #[serde(rename = "enum", skip_serializing_if = "Option::is_none")]
        allowed: Option<&'static [&'static str]>,
    },
    Integer {
        minimum: u64,
        maximum: u64,
    },
    Boolean,
    Null,
    Array {
        items: Box<Property>,
        #[serde(rename = "maxItems")]
        max_items: usize,
    },
    Object {
        properties: BTreeMap<&'static str, SchemaProperty>,
        #[serde(rename = "additionalProperties")]
        additional_properties: bool,
    },
}

impl Property {
    // 构建自由文本或限定枚举值的字符串参数。
    fn string(allowed: Option<&'static [&'static str]>) -> Self {
        Self::String { allowed }
    }
}

// 声明接收字段级补丁的搜索动作，服务器还会验证每种动作允许的字段。
fn catalog_search_tool() -> FunctionTool {
    let enumeration = |values| Property::string(Some(values));
    let positive = |maximum| Property::Integer {
        minimum: 1,
        maximum,
    };
    let year = || positive(9999);
    let duration = || positive(super::search::MAX_MINUTES as u64);
    let properties = [
        ("kind", enumeration(&["all", "movie", "series"])),
        ("keyword", Property::string(None)),
        (
            "genres",
            Property::Array {
                items: Box::new(Property::string(None)),
                max_items: 20,
            },
        ),
        ("genre_match", enumeration(&["any", "all"])),
        ("year_min", year()),
        ("year_max", year()),
        ("min_duration_minutes", duration()),
        ("max_duration_minutes", duration()),
        ("visibility", enumeration(&["all", "public", "private"])),
        (
            "sort",
            enumeration(&["recent", "year_asc", "year_desc", "name_asc"]),
        ),
        ("size", positive(u64::MAX)),
    ]
    .into_iter()
    .map(|(name, property)| {
        (
            name,
            SchemaProperty::Nullable {
                any_of: [property, Property::Null],
            },
        )
    })
    .collect();
    FunctionTool::new(
        "catalog_search",
        "从影片目录查找可点播结果。action 为 start（独立查找，使用 patch）、refine（修改当前条件，必须给出 patch）、next（翻批）、detail（查看当前批第 position 项）或 clarify（条件含糊）。patch 中省略的字段保留，null 清除，其余覆盖。genres 只用明确的题材名称。使用独立数字表示包含端点的年份或分钟。",
        [
            (
                "action",
                enumeration(&["start", "refine", "next", "detail", "clarify"]),
            ),
            (
                "patch",
                Property::Object {
                    properties,
                    additional_properties: false,
                },
            ),
            ("position", positive(u64::MAX)),
        ],
        &["action"],
    )
}

// 根据会话角色声明模型可用的工具。后端仍须校验模型提交的参数和权限。
pub(super) fn tools(is_admin: bool) -> Vec<FunctionTool> {
    let text = || Property::string(None);
    let kind = || Property::string(Some(&["movie", "series"]));
    let mut tools = vec![
        catalog_search_tool(),
        FunctionTool::new(
            "search_content",
            "用户只问有没有指定片名时使用，也支持管理员按名称检查草稿。普通找片使用 catalog_search。",
            [("name", text())],
            &["name"],
        ),
        FunctionTool::new(
            "list_content",
            "用户明确请求片单时使用，返回可点播卡片，默认每批 5 条，超过 10 条以 10 条为一批。仅私密片单设置 private_only 为 true。只有明确指定页码时才设置 page；继续翻页和搜索追问使用 catalog_search。",
            [
                ("kind", kind()),
                (
                    "page",
                    Property::Integer {
                        minimum: 1,
                        maximum: super::search::MAX_PAGE,
                    },
                ),
                (
                    "size",
                    Property::Integer {
                        minimum: 1,
                        maximum: u64::MAX,
                    },
                ),
                ("private_only", Property::Boolean),
            ],
            &[],
        ),
        FunctionTool::new(
            "count_content",
            "用户问整个片库有多少已发布影片时使用。网站直接生成数量回复；privacy 可选公开、私密或全部，kind 省略时包含电影和剧集。多条件找片时由 catalog_search 给出结果总数。",
            [
                ("kind", kind()),
                (
                    "privacy",
                    Property::string(Some(&["public", "private", "all"])),
                ),
            ],
            &[],
        ),
        FunctionTool::new(
            "series_counts",
            "按本轮用户给出的剧名，直接查询季数、总集数和每季已发布集数。",
            [("name", text())],
            &["name"],
        ),
        FunctionTool::new(
            "content_details",
            "按本轮用户给出的片名直接查询详情。kind 不明确时同时查电影和剧集。按当前结果序号引用时使用 catalog_search。",
            [("kind", kind()), ("name", text())],
            &["name"],
        ),
    ];
    if is_admin {
        tools.push(FunctionTool::new(
            "propose_draft",
            "用户明确要求新建时，提出一条待管理员确认的草稿。",
            [("kind", kind()), ("name", text())],
            &["kind", "name"],
        ));
    }
    tools
}
