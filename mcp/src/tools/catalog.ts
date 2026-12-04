import type { McpServer } from '@modelcontextprotocol/server';
import { z } from 'zod';
import type { MovieHarborClient } from '../services/movie-harbor-client.js';
import { MovieHarborClientError } from '../services/error-mapper.js';
import { normalizedName, parseApi, readOnlyAnnotations, toolResult, durationMinutesFromSeconds } from '../schemas/common.js';
import { searchMoviesInput, searchSeriesInput, getSeriesStructureInput, searchMoviesOutput, searchSeriesOutput, getSeriesStructureOutput, apiMovie, apiSeries } from '../schemas/content.js';

// 名称搜索候选必须含名称；各领域继续决定自己的输出字段和下一步操作。
type NamedCandidate = { name: string };

// 电影和剧集查询收到已验证列表后统一执行名称匹配、精确标记和歧义统计。
function matchNamedCandidates<T extends NamedCandidate>(name: string, candidates: T[]) {
  const normalized_name = normalizedName(name);
  const matches = candidates
    .filter(candidate => normalizedName(candidate.name).includes(normalized_name))
    .map(candidate => ({ ...candidate, exact: normalizedName(candidate.name) === normalized_name }));
  const exact_match_count = matches.filter(candidate => candidate.exact).length;
  return { normalized_name, matches, exact_match_count, requires_selection: exact_match_count > 1 };
}

// 按名称查询电影候选并标记精确匹配。
export async function searchMovies(input: unknown, client: MovieHarborClient) {
  const { name } = searchMoviesInput.parse(input);
  const candidates = parseApi(z.array(apiMovie), await client.json('GET', '/api/admin/movies'));
  const matched = matchNamedCandidates(name, candidates);
  const matches = matched.matches.map(movie => ({ id: movie.id, name: movie.name, year: movie.year, duration_minutes: durationMinutesFromSeconds(movie.duration_seconds),
    status: movie.status, version: movie.version, is_private: movie.is_private, has_poster: movie.poster !== null, has_video: movie.video !== null, exact: movie.exact }));
  return toolResult(searchMoviesOutput, { query: name, ...matched, matches,
    next_actions: matches.length ? ['update_movie_metadata'] : ['create_movie'] }, matches.length ? `找到 ${matches.length} 个电影候选，请明确选择后再操作。` : '未找到电影候选，可显式创建电影草稿。');
}
// 按名称查询剧集候选并标记精确匹配。
export async function searchSeries(input: unknown, client: MovieHarborClient) {
  const { name } = searchSeriesInput.parse(input);
  const candidates = parseApi(z.array(apiSeries), await client.json('GET', '/api/admin/series'));
  const matched = matchNamedCandidates(name, candidates);
  const matches = matched.matches.map(series => ({ id: series.id, name: series.name, year: series.year, status: series.status, version: series.version,
    is_private: series.is_private, has_poster: series.poster !== null, season_count: series.seasons.length,
    episode_count: series.seasons.reduce((count, season) => count + season.episodes.length, 0), exact: series.exact }));
  return toolResult(searchSeriesOutput, { query: name, ...matched, matches,
    next_actions: matches.length ? ['get_series_structure', 'update_series_metadata'] : ['create_series'] }, matches.length ? `找到 ${matches.length} 个剧集候选，请明确选择后再操作。` : '未找到剧集候选，可显式创建剧集草稿。');
}
// 读取指定剧集结构并给出后续操作。
export async function getSeriesStructure(input: unknown, client: MovieHarborClient) {
  const { series_id } = getSeriesStructureInput.parse(input);
  const series = parseApi(apiSeries, await client.json('GET', `/api/admin/series/${series_id}`));
  if (series.id !== series_id) throw new MovieHarborClientError('invalid_response');
  const archived = series.status === 'archived';
  return toolResult(getSeriesStructureOutput, { series_id: series.id, version: series.version, status: series.status,
    seasons: series.seasons.map(season => ({ id: season.id, number: season.number, name: season.name ?? null, episodes: season.episodes.map(({ video, ...episode }) => ({ ...episode, has_video: video !== null })) })),
    next_actions: archived ? [] : series.seasons.length ? ['create_episode', 'set_season_name'] : ['create_season'] }, archived
    ? `剧集已归档，MCP 已停止创建季或单集；请由管理员处理。`
    : `已读取剧集结构，共 ${series.seasons.length} 季。`);
}
// 构建服务器时注册内容查询工具。
export function registerCatalogTools(server: McpServer, client: MovieHarborClient) {
  // 注册 search_movies：按名称查询电影候选；仅 trim 与大小写用于精确标记，不自动选择或合并。
  server.registerTool('search_movies', { description: '按名称查询电影候选；仅 trim 与大小写用于精确标记，不自动选择或合并。', inputSchema: searchMoviesInput, outputSchema: searchMoviesOutput, annotations: readOnlyAnnotations }, input => searchMovies(input, client));
  // 注册 search_series：按名称查询剧集候选；仅 trim 与大小写用于精确标记，不自动选择或合并。
  server.registerTool('search_series', { description: '按名称查询剧集候选；仅 trim 与大小写用于精确标记，不自动选择或合并。', inputSchema: searchSeriesInput, outputSchema: searchSeriesOutput, annotations: readOnlyAnnotations }, input => searchSeries(input, client));
  // 注册 get_series_structure：只读获取一个明确剧集的季、单集和版本。
  server.registerTool('get_series_structure', { description: '只读获取一个明确剧集的季、单集和版本。', inputSchema: getSeriesStructureInput, outputSchema: getSeriesStructureOutput, annotations: readOnlyAnnotations }, input => getSeriesStructure(input, client));
}
