import { assertEpisodeIdentity } from '../schemas/episode-identity.js';
import type { McpServer } from '@modelcontextprotocol/server';
import type { MovieHarborClient } from '../services/movie-harbor-client.js';
import { MovieHarborClientError } from '../services/error-mapper.js';
import { parseApi, writeAnnotations, toolResult, contentResult, roundedDurationSeconds } from '../schemas/common.js';
import { createSeriesInput, createSeriesOutput, createSeasonInput, createSeasonOutput, setSeasonNameInput, setSeasonNameOutput, createEpisodeInput, episodeOutput, updateSeriesInput, updateEpisodeInput, apiSeries, apiEpisodeEnvelope } from '../schemas/content.js';

// 确认入库后创建剧集草稿并校验结果。
export async function createSeries(input: unknown, client: MovieHarborClient) {
  const { visibility, confirmed: _confirmed, ...metadata } = createSeriesInput.parse(input);
  const is_private = visibility === 'private';
  // 创建只写整剧基本信息；校验保存的访问范围后返回新版本，由调用方另行创建季。
  const series = parseApi(apiSeries, await client.json('POST', '/api/admin/series', { ...metadata, is_private }));
  if (series.is_private !== is_private) throw new MovieHarborClientError('invalid_response');
  return toolResult(createSeriesOutput, { id: series.id, version: series.version, status: series.status, next_actions: ['create_season'] }, `已创建完整${is_private ? '私密' : '公开'}剧集草稿。`);
}
// 确认入库后向指定剧集创建季并返回版本。
export async function createSeason(input: unknown, client: MovieHarborClient) {
  const { series_id, name, confirmed: _confirmed, ...body } = createSeasonInput.parse(input);
  // 使用确认时的父级版本创建季，再从整剧响应中唯一定位新季，避免返回其他季的标识。
  const series = parseApi(apiSeries, await client.json('POST', `/api/admin/series/${series_id}/seasons`, { ...body, ...(name === undefined ? {} : { name: name || null }) }));
  const seasons = series.seasons.filter(season => season.number === body.number);
  if (series.id !== series_id || seasons.length !== 1 || (seasons[0]?.name ?? null) !== (name || null)) {
    throw new MovieHarborClientError('invalid_response');
  }
  return toolResult(createSeasonOutput, { series_id, series_version: series.version, season_id: seasons[0]!.id, name: seasons[0]?.name ?? null, next_actions: ['create_episode'] }, '已创建季，请使用最新剧集版本继续操作。');
}
// 用户确认后单独保存或清空指定季的显示名称，并核对写入响应。
export async function setSeasonName(input: unknown, client: MovieHarborClient) {
  const { series_id, season_id, version, name } = setSeasonNameInput.parse(input);
  const normalizedName = name || null;
  // 专用路由只允许更新名称；回执必须包含匹配的季、名称和有效父版本。
  const series = parseApi(apiSeries, await client.json('PATCH', `/api/admin/series/${series_id}/seasons/${season_id}/name`, {
    version, name: normalizedName,
  }));
  const seasons = series.seasons.filter(season => season.id === season_id);
  if (series.id !== series_id || seasons.length !== 1 || seasons[0]?.name !== normalizedName
    || (series.version !== version && series.version !== version + 1)) {
    throw new MovieHarborClientError('invalid_response');
  }
  return toolResult(setSeasonNameOutput, { series_id, season_id, series_version: series.version,
    name: normalizedName, next_actions: ['get_series_structure'] },
  normalizedName === null ? '已恢复默认季名称。' : '已保存自定义季名称。');
}

// 确认入库后向指定季创建单集并返回版本。
export async function createEpisode(input: unknown, client: MovieHarborClient) {
  const { series_id, season_id, confirmed: _confirmed, ...body } = createEpisodeInput.parse(input);
  body.duration_seconds = roundedDurationSeconds(body.duration_seconds);
  // 写入后按父剧集、季和集序号逐层核对返回目标，匹配失败时不继续上传。
  const response = parseApi(apiSeries, await client.json('POST', `/api/admin/series/${series_id}/seasons/${season_id}/episodes`, body));
  const seasons = response.seasons.filter(season => season.id === season_id);
  if (response.id !== series_id || seasons.length !== 1) throw new MovieHarborClientError('invalid_response');
  const episodes = seasons[0]!.episodes.filter(episode => episode.number === body.number);
  if (episodes.length !== 1) throw new MovieHarborClientError('invalid_response');
  const created = episodes[0]!;
  return toolResult(episodeOutput, { id: created.id, version: created.version, status: created.status, series_version: response.version,
    next_actions: ['upload_episode_video'] }, '已创建具名、含时长的单集草稿。');
}
// 按版本更新剧集元数据。
export async function updateSeriesMetadata(input: unknown, client: MovieHarborClient) {
  const { series_id, ...patch } = updateSeriesInput.parse(input);
  // 仅更新传入字段并携带版本；返回身份不符时拒绝继续使用响应。
  const series = parseApi(apiSeries, await client.json('PATCH', `/api/admin/series/${series_id}`, patch));
  if (series.id !== series_id) throw new MovieHarborClientError('invalid_response');
  return toolResult(contentResult, { id: series.id, version: series.version, status: series.status, next_actions: ['get_series_structure'] }, '已更新剧集元数据。');
}
// 按版本更新指定单集元数据。
export async function updateEpisodeMetadata(input: unknown, client: MovieHarborClient) {
  const { series_id, season_id, episode_id, ...patch } = updateEpisodeInput.parse(input);
  if (patch.duration_seconds !== undefined) patch.duration_seconds = roundedDurationSeconds(patch.duration_seconds);
  // 在完整层级路径下按单集版本更新；响应层级必须一致，后续操作才能使用返回版本。
  const response = parseApi(apiEpisodeEnvelope, await client.json('PATCH', `/api/admin/series/${series_id}/seasons/${season_id}/episodes/${episode_id}`, patch));
  const episode = response.episode;
  assertEpisodeIdentity(response, { episode_id, season_id, series_id });
  return toolResult(episodeOutput, { id: episode.id, version: episode.version, status: episode.status, series_version: response.series_version,
    next_actions: episode.video ? ['replace_episode_video', 'transition_content_lifecycle'] : ['upload_episode_video'] }, '已更新单集元数据。');
}
// 构建服务器时注册剧集、季和单集工具。
export function registerSeriesTools(server: McpServer, client: MovieHarborClient) {
  // 注册 create_series：创建完整剧集草稿，必须提供非空简介、年代、题材和暂存海报 token，并携带入库确认 confirmed: true；访问范围默认公开，可显式选择私密；不隐式创建季或单集。
  server.registerTool('create_series', { description: '创建完整剧集草稿，必须提供非空简介、年代、题材和暂存海报 token，并携带入库确认 confirmed: true；访问范围默认公开，可显式选择私密；不隐式创建季或单集。', inputSchema: createSeriesInput, outputSchema: createSeriesOutput, annotations: writeAnnotations }, input => createSeries(input, client));
  // 注册 create_season：按剧集 ID 和版本显式创建一个季，必须携带入库确认 confirmed: true；访问范围继承整剧；已归档剧集停止并由管理员处理。
  server.registerTool('create_season', { description: '按剧集 ID 和版本显式创建一个季，可选填 name 自定义季名称。必须携带入库确认 confirmed: true；访问范围继承整剧；已归档剧集停止并由管理员处理。', inputSchema: createSeasonInput, outputSchema: createSeasonOutput, annotations: writeAnnotations }, input => createSeason(input, client));
  // 季名可独立修改，调用方须提供当前父版本和确认。
  server.registerTool('set_season_name', {
    description: '确认后按剧集 ID、季 ID 和当前剧集版本修改季名称。name 为 null 或留白时恢复默认名称。',
    inputSchema: setSeasonNameInput, outputSchema: setSeasonNameOutput, annotations: writeAnnotations,
  }, input => setSeasonName(input, client));
  // 注册 create_episode：按剧集版本在明确季下创建单集草稿，必须提供非空单集名称、秒数时长（自动按分钟四舍五入，最少 1 分钟）和入库确认 confirmed: true；访问范围继承整剧；已归档父剧集停止并由管理员处理。
  server.registerTool('create_episode', { description: '按剧集版本在明确季下创建单集草稿，必须提供非空单集名称、秒数时长（自动按分钟四舍五入，最少 1 分钟）和入库确认 confirmed: true；访问范围继承整剧；已归档父剧集停止并由管理员处理。', inputSchema: createEpisodeInput, outputSchema: episodeOutput, annotations: writeAnnotations }, input => createEpisode(input, client));
  // 注册 update_series_metadata：按剧集 ID 和版本仅更新提交的元数据字段。
  server.registerTool('update_series_metadata', { description: '按剧集 ID 和版本仅更新提交的元数据字段。', inputSchema: updateSeriesInput, outputSchema: contentResult, annotations: writeAnnotations }, input => updateSeriesMetadata(input, client));
  // 注册 update_episode_metadata：按明确剧集、季、单集 ID 和单集版本仅更新元数据；提交的秒数时长自动按分钟四舍五入，最少 1 分钟。
  server.registerTool('update_episode_metadata', { description: '按明确剧集、季、单集 ID 和单集版本仅更新元数据；提交的秒数时长自动按分钟四舍五入，最少 1 分钟。', inputSchema: updateEpisodeInput, outputSchema: episodeOutput, annotations: writeAnnotations }, input => updateEpisodeMetadata(input, client));
}
