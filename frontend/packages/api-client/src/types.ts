// 电影或剧集的内容类别，供公开目录与管理内容响应区分条目。
export type ContentKind = "movie" | "series";
// 目录筛选可选全部、电影或剧集，供公开及管理列表查询。
export type CatalogKind = "all" | ContentKind;
// 公开目录支持的稳定排序枚举，供 URL 状态和 API 查询共享。
export type CatalogSort = "recent" | "year_desc" | "year_asc" | "name_asc";
// 草稿、已发布或已归档的生命周期状态，供管理端筛选和操作。
export type ContentStatus = "draft" | "published" | "archived";

// 公开内容的题材标识和名称，不包含管理状态。
export interface PublicGenre { id: string; name: string }
// 当前身份可见的已发布内容实际使用的题材和年份筛选项。
export interface CatalogFacets { genres: PublicGenre[]; years: number[] }
// 公开目录单张卡片所需的访问范围、元数据、海报和题材。
export interface CatalogCard {
  douban_rating?: number | null;
  is_private: boolean;
  id: string; kind: ContentKind; name: string; year: number | null; poster_url: string | null;
  published_at: string; genres: PublicGenre[]; genre_count: number;
}
// 公开目录请求返回的页码、总数和卡片列表。
export interface CatalogPage { page: number; size: number; total: number; items: CatalogCard[] }
// 管理统一列表中的内容摘要，包含状态、版本及访问范围。
export interface AdminContentListItem {
  is_private: boolean;
  id: string;
  kind: ContentKind;
  name: string;
  status: ContentStatus;
  version: number;
  created_at: string;
  poster_url: string | null;
}
// 管理内容接口返回的分页边界和当前页条目。
export interface AdminContentPage {
  page: number;
  size: number;
  total: number;
  items: AdminContentListItem[];
}
// 批量内容操作中的单个乐观锁目标，供管理页提交当前页选择。
export interface AdminBulkTarget { kind: ContentKind; id: string; version: number }
// 管理内容支持的三种原子批量请求，判别字段决定其余必需参数。
export type AdminBulkActionRequest =
  | { action: "set_privacy"; is_private: boolean; targets: AdminBulkTarget[] }
  | { action: "update_genres"; mode: "add" | "remove"; genre_ids: string[]; targets: AdminBulkTarget[] }
  | { action: "archive"; targets: AdminBulkTarget[] };
// 批量目标问题的稳定原因，供界面标记对应内容行。
export type AdminBulkTargetProblemReason = "not_found" | "version_conflict" | "invalid_state";
// 批量题材问题的稳定原因，供确认框标记不存在或停用题材。
export type AdminBulkGenreProblemReason = "not_found" | "inactive";
// 批量事务失败时返回的目标或题材问题，不包含名称和当前版本。
export type AdminBulkProblem =
  | { scope: "target"; kind: ContentKind; id: string; reason: AdminBulkTargetProblemReason }
  | { scope: "genre"; genre_id: string; reason: AdminBulkGenreProblemReason };
// 批量成功条目中的最终题材摘要。
export interface AdminBulkGenreSummary { id: string; name: string }
// 单个批量目标提交后的最终版本、状态、访问范围和题材。
export interface AdminBulkActionResult {
  kind: ContentKind;
  id: string;
  version: number;
  status: ContentStatus;
  is_private: boolean;
  genres: AdminBulkGenreSummary[];
}
// 原子批量请求全部成功后的结果集合。
export interface AdminBulkActionResponse { results: AdminBulkActionResult[] }
// 系统概览总状态只表示当前是否存在需要管理员关注的稳定告警。
export type AdminSystemStatus = "healthy" | "attention";
// 媒体卷状态由后端结合容量采样和保留空间规则确定，前端不得重新推断。
export type AdminSystemVolumeStatus = "healthy" | "space_low" | "unavailable";
// 首期系统概览只公开容量不可用和空间不足两个稳定告警码。
export type AdminSystemWarningCode = "storage_capacity_unavailable" | "storage_space_low";
// 一类内容按草稿、已发布和已归档生命周期拆分的数量。
export interface AdminSystemLifecycleCounts { draft: number; published: number; archived: number }
// 一类媒体资产在数据库中的数量和声明字节数。
export interface AdminSystemAssetCounts { count: number; bytes: number }
// 系统概览一次一致性快照中的内容、账号和媒体摘要。
export interface AdminSystemCounts {
  movies: AdminSystemLifecycleCounts;
  series: AdminSystemLifecycleCounts;
  episodes: AdminSystemLifecycleCounts;
  viewer_users: number;
  active_viewer_users: number;
  posters: AdminSystemAssetCounts;
  videos: AdminSystemAssetCounts;
}
// 单个媒体卷的容量采样、保留空间、上传接受状态和数据库资产摘要。
export interface AdminSystemVolume {
  number: number;
  status: AdminSystemVolumeStatus;
  total_bytes: number | null;
  available_bytes: number | null;
  reserve_bytes: number;
  writable_bytes: number | null;
  accepts_uploads: boolean;
  asset_count: number;
  recorded_asset_bytes: number;
}
// 系统概览返回的稳定、非敏感告警。
export interface AdminSystemWarning {
  code: AdminSystemWarningCode;
  scope: string;
  message: string;
}
// 应用无法验证外部备份时返回的固定事实边界。
export interface AdminSystemBackup { status: "unverifiable" }
// 管理员系统概览的完整只读响应。
export interface AdminSystemOverview {
  sampled_at: string;
  application_version: string;
  status: AdminSystemStatus;
  counts: AdminSystemCounts;
  volumes: AdminSystemVolume[];
  backup: AdminSystemBackup;
  warnings: AdminSystemWarning[];
}
// 管理统一列表支持的访问范围、类别、状态、名称和页码筛选。
export interface AdminContentListQuery {
  privacy?: "public" | "private";
  kind?: CatalogKind;
  status?: ContentStatus;
  name?: string;
  page?: number;
}
// 演员姓名与可选的饰演角色，供同一份电影或剧集资料共用。
export interface CastMember { name: string; character?: string | null }
// 豆瓣评分与演职人员。写入时只提交要修改的字段，空值可清除。
export interface ScreenInfo {
  credit_photos?: Record<string, string>;
  douban_rating?: number | null;
  douban_url?: string | null;
  directors?: string[];
  writers?: string[];
  cast?: CastMember[];
  credits_source_url?: string | null;
}
// 公开电影详情及其可选视频和字幕 URL，供详情页和播放器使用。
export interface MovieDetail {
  screen_info?: ScreenInfo | null;
  is_private: boolean;
  id: string; kind: "movie"; name: string; synopsis: string; year: number | null;
  duration_seconds: number | null; poster_url: string | null; video_url: string | null; subtitle_url: string | null; genres: PublicGenre[];
}
// 公开剧集中的单集名称、序号、时长和可选视频及字幕 URL，供展示和选集使用。
export interface PublicEpisode {
  id: string; number: number; name: string; duration_seconds: number | null; video_url: string | null; subtitle_url: string | null;
}
// 公开剧集详情中的季序号及其可见单集。
export interface PublicSeason { id: string; number: number; name?: string | null; episodes: PublicEpisode[] }
// 公开剧集详情、访问范围和可见季列表，不包含管理媒体路径。
export interface SeriesDetail {
  screen_info?: ScreenInfo | null;
  is_private: boolean;
  id: string; kind: "series"; name: string; synopsis: string; year: number | null;
  poster_url: string | null; genres: PublicGenre[]; seasons: PublicSeason[];
}

// 管理员登录时提交的账号名称和密码。
export interface LoginRequest { name: string; password: string }
// 管理员登录成功返回的账号名称；会话令牌需另行获取。
export interface LoginResponse { name: string }
// 管理员会话恢复返回的账号名称和 CSRF 令牌。
export interface SessionResponse { name: string; csrf_token: string }
// 管理员及普通用户修改本人密码时提交的当前密码和新密码。
export interface ChangePasswordRequest { current_password: string; new_password: string }
// 普通用户独立登录接口使用的用户名与密码。
export interface ViewerLoginRequest { username: string; password: string }
// 普通用户登录成功返回的用户名；会话令牌需另行获取。
export interface ViewerLoginResponse { username: string }
// 普通用户会话恢复返回的用户名和 CSRF 令牌。
export interface ViewerSessionResponse { viewer_id: string; username: string; csrf_token: string }
// 普通用户播放进度支持的内容目标，供单条写入和规范快照共享。
export type ViewerProgressKind = "movie" | "episode";
// 普通用户可移除电影、单集或整剧，供永久墓碑请求使用。
export type ViewerProgressRemovalKind = ViewerProgressKind | "series";
// 单条播放位置包含完成状态和原始客户端时间，供离线冲突合并。
export interface ViewerProgressInput {
  position_seconds: number; duration_seconds: number; completed: boolean; updated_at: string;
}
// 批量播放位置额外携带目标，供合并接口逐项处理。
export interface ViewerProgressMergeInput extends ViewerProgressInput { kind: ViewerProgressKind; id: string }
// 剧集游标记录最近选择的单集及原始客户端时间。
export interface ViewerSeriesCursorInput { series_id: string; episode_id: string; updated_at: string }
// 删除操作保留最初客户端时间，供离线重试保持冲突顺序。
export interface ViewerProgressRemovalRequest { removed_at: string }
// 批量删除额外携带目标范围和标识。
export interface ViewerProgressRemovalInput extends ViewerProgressRemovalRequest { kind: ViewerProgressRemovalKind; id: string }
// 一次进度合并包含播放位置、剧集游标和删除墓碑。
export interface ViewerProgressMergeRequest {
  progress: ViewerProgressMergeInput[]; cursors: ViewerSeriesCursorInput[]; removals: ViewerProgressRemovalInput[];
}
// 服务端规范播放位置可包含单集所属剧集，供继续观看聚合。
export interface ViewerProgressRecord extends ViewerProgressInput {
  kind: ViewerProgressKind; id: string; series_id?: string;
}
// 服务端规范剧集游标供跨设备进入播放器时定位。
export interface ViewerSeriesCursorRecord extends ViewerSeriesCursorInput {}
// 每项合并结果说明是否接受、忽略或因旧目标被拒绝。
export interface ViewerProgressMergeResult {
  operation: "progress" | "cursor" | "removal"; id: string;
  status: "accepted" | "ignored" | "rejected"; reason?: "not_found";
}
// 进度接口返回当前有效的规范快照和本次逐项结果。
export interface ViewerProgressSnapshot {
  progress: ViewerProgressRecord[]; cursors: ViewerSeriesCursorRecord[]; results: ViewerProgressMergeResult[];
}

// 观看历史条目的通用字段，用于展示海报、访问范围和最近观看进度。
interface ViewerHistoryEntry {
  id: string; name: string; position_seconds: number; duration_seconds: number; updated_at: string;
  poster_url: string | null; year: number | null; is_private: boolean;
}

// 单集保留精确的所属剧集与季集信息，用于构建续播地址。
export type ViewerHistoryItem = ViewerHistoryEntry & (
  { kind: "movie" } | { kind: "episode"; series_id: string; series_name: string; season_number: number; season_name?: string | null; episode_number: number }
);

// 服务端已过滤的观看历史分页结果，供页面判断是否可以继续加载。
export interface ViewerHistoryPage {
  page: number; size: number; total: number; items: ViewerHistoryItem[];
}
// 管理用户列表中单个普通用户的版本和会话摘要。
export interface ViewerUserSummary {
  id: string; username: string; version: number; created_at: string;
  last_login_at: string | null; has_active_session: boolean;
}
// 管理用户列表返回的用户总数、活跃数和最近用户。
export interface ViewerUserOverview {
  total_users: number; active_users: number; latest_user: ViewerUserSummary | null;
}
// 管理用户列表返回的分页数据及用户概览。
export interface ViewerUserPage {
  page: number; size: number; total: number; items: ViewerUserSummary[]; summary: ViewerUserOverview;
}
// 管理用户列表请求支持的搜索词、页码和页大小。
export interface ViewerUserListQuery { q?: string; page?: number; size?: 20 }
// 创建普通用户时提交的用户名和密码。
export interface CreateViewerUserRequest { username: string; password: string }
// 管理员重置普通用户密码时提交的版本和新密码。
export interface ChangeViewerUserPasswordRequest { version: number; new_password: string }
// 管理端创建题材时提交的名称。
export interface CreateGenreRequest { name: string }
// 管理端重命名题材时提交的新名称。
export interface UpdateGenreRequest { name: string }
// 管理题材列表返回的标识、排序和启用状态。
export interface GenreResponse { id: string; name: string; sort_order: number; enabled: boolean }
// 管理端提交题材排序时的一项标识和目标顺序。
export interface ReorderGenre { id: string; sort_order: number }
// 提交题材排序时使用的条目集合。
export interface ReorderGenresRequest { items: ReorderGenre[] }
// 管理内容详情中的题材标识、名称和启用状态。
export interface GenreSummary { id: string; name: string; enabled: boolean }
// 管理内容详情中的媒体元数据；local_path 为受控存储派生的容器路径，不属于公开 API。
export interface MediaSummary {
  id: string; url: string; local_path: string; original_name: string; mime_type: string; byte_size: number;
}
// 管理电影详情，含生命周期、版本、题材以及海报、视频和可选字幕摘要。
export interface MovieResponse {
  screen_info?: ScreenInfo | null;
  is_private: boolean;
  id: string; name: string; synopsis: string; year: number | null; duration_seconds: number | null;
  status: ContentStatus; version: number; published_at: string | null; archived_at: string | null;
  created_at: string; updated_at: string; genres: GenreSummary[]; poster: MediaSummary | null; video: MediaSummary | null;
  subtitle: MediaSummary | null;
}
// 管理端创建电影时提交名称及初始访问范围。
export interface CreateMovieRequest { name: string; is_private: boolean; screen_info?: ScreenInfo }
// 管理电影列表按状态和名称筛选的可选条件。
export interface MovieListQuery { status?: ContentStatus; name?: string }
// 管理写操作使用的乐观并发版本。
export interface VersionRequest { version: number }
// 管理端切换内容访问范围时提交的版本和私密标记。
export interface PrivacyRequest { version: number; is_private: boolean }
// 管理端修改草稿电影时提交版本及可选字段：name、synopsis 的 null 被拒绝，
// genre_ids 的 null 保留原关联，只有 year、duration_seconds 的 null 清除对应数值。
export interface UpdateMovieRequest {
  screen_info?: ScreenInfo | null;
  version: number; name?: string | null; synopsis?: string | null; year?: number | null;
  duration_seconds?: number | null; genre_ids?: string[] | null;
}
// 管理单集详情，含生命周期、版本、视频和可选字幕摘要。
export interface EpisodeResponse {
  id: string; season_id: string; number: number; name: string; duration_seconds: number | null;
  status: ContentStatus; version: number; published_at: string | null; archived_at: string | null;
  created_at: string; updated_at: string; video: MediaSummary | null; subtitle: MediaSummary | null;
}
// 管理剧集中的季标识、序号及完整单集响应。
export interface SeasonResponse { id: string; number: number; name?: string | null; episodes: EpisodeResponse[] }
// 管理剧集详情，含生命周期、版本、海报、题材及季列表。
export interface SeriesResponse {
  screen_info?: ScreenInfo | null;
  is_private: boolean;
  id: string; name: string; synopsis: string; year: number | null; status: ContentStatus; version: number;
  published_at: string | null; archived_at: string | null; created_at: string; updated_at: string;
  genres: GenreSummary[]; poster: MediaSummary | null; seasons: SeasonResponse[];
}
// 管理端创建剧集时提交名称及初始访问范围。
export interface CreateSeriesRequest { name: string; is_private: boolean; screen_info?: ScreenInfo }
// 管理剧集列表按状态和名称筛选的可选条件。
export interface SeriesListQuery { status?: ContentStatus; name?: string }
// 管理端新增季时提交所属剧集版本和季序号。
export interface CreateSeasonRequest { version: number; number: number; name?: string | null }
// 管理端修改季序号时提交所属剧集版本和新序号。
export interface UpdateSeasonRequest { version: number; number: number; name?: string | null }
// 管理端新增单集时提交剧集版本、集序号和管理员输入的名称。
export interface CreateEpisodeRequest { version: number; number: number; name: string }
// 管理端修改草稿剧集时提交版本及可选字段：name、synopsis 的 null 被拒绝，
// genre_ids 的 null 保留原关联，year 的 null 清除年份。
export interface UpdateSeriesRequest {
  screen_info?: ScreenInfo | null;
  version: number; name?: string | null; synopsis?: string | null; year?: number | null; genre_ids?: string[] | null;
}
// 管理端修改草稿单集时提交版本及可选字段：number、name 的 null 被拒绝，
// duration_seconds 的 null 清除时长。
export interface UpdateEpisodeRequest {
  version: number; number?: number | null; name?: string | null; duration_seconds?: number | null;
}
// 单集操作返回的单集数据及其所属剧集版本。
export interface EpisodeEnvelope { series_version: number; episode: EpisodeResponse }
// 管理媒体上传或移除后返回内容版本；单集同时返回所属剧集版本。
export interface MediaWriteVersion { version: number; series_version?: number }
// 管理媒体上传成功返回的资产信息及版本，供编辑器继续保存。
export interface MediaAssetResponse extends MediaWriteVersion {
  id: string; original_name: string; mime_type: string; byte_size: number;
}
// 管理端删除电影或整剧前读取的名称、版本和关联数量。
export interface DeleteImpactResponse {
  name: string; version: number; season_count: number; episode_count: number;
  media_count: number;
}
// 管理端删除季或单集前读取的显示名称、版本和关联数量。
export interface ChildDeleteImpactResponse {
  display_name: string; version: number; season_count: number; episode_count: number;
  media_count: number;
}
// 管理删除操作成功后返回的同步删除媒体数量。
export interface DeleteResultResponse {
  deleted_media_count: number;
}

// 区分两个独立的会话域，供助手选择对应的接口。
export type AgentAccountRole = "admin" | "viewer";
// 描述管理员可以确认创建的草稿。
export interface AgentDraft { kind: "movie" | "series"; name: string }
// 搜索卡片使用的站内播放目标；剧集指向当前首个有效发布单集。
export type AgentPlaybackTarget =
  | { kind: "movie"; movie_id: string }
  | { kind: "series"; series_id: string; episode_id: string };
// 表示卡片可展示的站内元数据，详情及播放链接由目标标识构造。
export interface AgentSearchCard {
  name: string;
  synopsis: string;
  is_private: boolean;
  year: number | null;
  duration_seconds: number | null;
  poster_url: string | null;
  genres: PublicGenre[];
  playback: AgentPlaybackTarget;
}
// 表示一批搜索结果；历史失效位置为 null，省略的总数无需重新推断。
export interface AgentSearchResult {
  turn_id: string;
  summary: string;
  page: number;
  size: number;
  total?: number;
  has_more: boolean;
  cards: Array<AgentSearchCard | null>;
}
// 表示保存的回复、可确认的草稿，以及可选的新搜索或锚点失效提示。
export interface AgentReply {
  id: string;
  reply: string;
  draft?: AgentDraft;
  search?: AgentSearchResult;
  search_notice?: string;
}
// 表示一轮已保存的问答及所属账号。
export interface AgentTurn {
  id: string;
  account: string;
  account_role: AgentAccountRole;
  prompt: string;
  reply: string;
  created_at: string;
  search?: AgentSearchResult;
}
// 表示问答历史、分页游标和首屏可选的当前搜索或失效提示。
export interface AgentHistory {
  items: AgentTurn[];
  next: string | null;
  active_search?: AgentSearchResult;
  search_notice?: string;
}

// 管理员审阅的日期边界使用 RFC 3339，开始时刻包含、结束时刻排除。
export interface AgentAuditDateRange { startAt?: string; endBefore?: string }

// 日期筛选的匹配总数独立于当前页；未筛选时使用账号摘要里的轮数。
export interface AgentAuditHistory extends AgentHistory { total?: number }


// 汇总一个有助手对话的账号，供管理员按账号审阅。
export interface AgentAuditAccount {
  id: string;
  account: string;
  account_role: AgentAccountRole;
  turn_count: number;
}
