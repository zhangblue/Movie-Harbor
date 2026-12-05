import { assertEpisodeIdentity } from '../schemas/episode-identity.js';
import type { ToolRegistry } from '../tool-workflow.js';
import type { CallToolResult } from '@modelcontextprotocol/server';
import { extname, isAbsolute, relative, sep } from 'node:path';
import { z } from 'zod';
import { tool } from 'langchain';
import { Annotation, StateGraph, START, END } from '@langchain/langgraph';
import { id, confirmed, parseApi, positiveInt, toolResult, version, writeAnnotations, destructiveAnnotations } from '../schemas/common.js';
import { getSystemOverviewOutput } from '../schemas/admin-maintenance.js';
import { apiEpisodeEnvelope, apiMovie } from '../schemas/content.js';
import { deleteGeneratedFile } from '../services/generated-files.js';
import { inspectVideo } from '../services/media-inspector.js';
import { MovieHarborClientError, type MovieHarborClient } from '../services/movie-harbor-client.js';
import { inspectUnchangedMediaFile } from '../services/media-file-identity.js';
import { inspectAllowedFile, revalidateAllowedFile } from '../services/path-policy.js';
import { UploadFileChangedAfterSendError } from '../services/upload-stream.js';
import { MaintenanceFailure, transitionContentLifecycle } from './content-maintenance.js';
import type { LocalMediaDependencies } from './local-media.js';

// 上传输入仅接受绝对路径；实际读取前还会验证目录和文件身份。
const localPath = z.string().refine(path => isAbsolute(path) && !path.includes('\0'), '必须使用不含 NUL 的绝对路径');
// 电影上传必须显式提供内容版本和入库确认，防止对过时目标写入。
export const uploadMovieVideoInput = z.strictObject({ movie_id: id, version, path: localPath, confirmed });
// 替换电影视频复用同一输入边界，是否已有视频由工具另外核对。
export const replaceMovieVideoInput = uploadMovieVideoInput;
// 单集上传携带完整层级及单集版本，供远端归属和并发检查使用。
export const uploadEpisodeVideoInput = z.strictObject({ series_id: id, season_id: id, episode_id: id, version, path: localPath, confirmed });
// 替换单集视频复用上传输入，替换意图由独立工具入口表达。
export const replaceEpisodeVideoInput = uploadEpisodeVideoInput;
// 上传结果向调用方报告媒体元数据、生成文件清理结果及仍需确认的后续动作。
const uploadFields = { id, version, media_id: id, mime_type: z.enum(['video/mp4', 'video/webm']), byte_size: z.number().int().nonnegative(),
  generated_file_deleted: z.boolean(), retained_generated_path: z.string().nullable(), next_actions: z.array(z.string()) };
// 电影上传返回内容的新版本，供后续独立发布使用。
export const movieUploadOutput = z.object(uploadFields);
// 单集上传还返回父剧集新版本，避免后续层级操作沿用旧版本。
export const episodeUploadOutput = z.object({ ...uploadFields, series_version: version });
// 校验管理 API 原子上传返回的媒体身份、格式、大小及内容版本。
const apiMovieUpload = z.object({ id: id.toLowerCase(), mime_type: z.enum(['video/mp4', 'video/webm']), byte_size: z.number().int().nonnegative(), version: positiveInt });
// 单集原子上传响应必须另外包含父级版本。
const apiEpisodeUpload = apiMovieUpload.extend({ series_version: version });

// 两种字幕上传以原始目标版本、文件和替换意图为写入依据，确认同时覆盖所需的转草稿。
const subtitleInputFields = {
  version: version.describe('发起上传前查询到的目标当前版本'),
  path: localPath.describe('允许目录内本地 UTF-8 WebVTT（.vtt）、SSA（.ssa）或 ASS（.ass）字幕的绝对路径，最大 5 MiB'),
  confirmed: confirmed.describe('用户已确认上传目标和字幕文件，包含上传所需的归档和转草稿'),
  replace: z.boolean().default(false).describe('默认首次上传。替换已有字幕时必须显式设为 true'),
};
// 电影字幕上传以电影标识定位目标，无草稿时会先转换状态。
const uploadMovieSubtitleInput = z.strictObject({ movie_id: id.toLowerCase().describe('电影 ID'), ...subtitleInputFields });
// 单集字幕上传同时验证所属剧集、季和两级并发版本。
const uploadEpisodeSubtitleInput = z.strictObject({
  series_id: id.toLowerCase().describe('所属剧集 ID'),
  season_id: id.toLowerCase().describe('所属季 ID'),
  episode_id: id.toLowerCase().describe('单集 ID'),
  series_version: version.describe('确认上传时看到的所属剧集版本'),
  ...subtitleInputFields,
});
// 显式空值表示可首次上传；缺失字段无法证明槽位为空。
const subtitleSlot = z.object({ id: id.toLowerCase() }).nullable();
// 读取电影详情时附带当前字幕槽位，用于检查替换意图。
const apiMovieSubtitleTarget = apiMovie.extend({ subtitle: subtitleSlot });
// 读取单集详情时沿用层级校验所需字段，同时要求当前字幕槽位。
const apiEpisodeSubtitleTarget = apiEpisodeEnvelope.extend({
  episode: apiEpisodeEnvelope.shape.episode.extend({ subtitle: subtitleSlot }),
});
// 字幕上传由后端提供格式和原始文件字节数，返回操作推进后的版本。
const subtitleUploadFields = { mime_type: z.enum(['text/vtt', 'text/x-ssa', 'text/x-ass']), byte_size: z.number().int().nonnegative(), version };
// 电影工具结果使用媒体 ID 标识新字幕，供后续操作核对。
const movieSubtitleOutput = z.object({ id, media_id: id, ...subtitleUploadFields });
// 单集工具结果同时提供父剧集新版本。
const episodeSubtitleOutput = movieSubtitleOutput.extend({ series_version: version });
// 后端上传响应的 id 属于媒体资产，由工具映射为 media_id。
const apiMovieSubtitleUpload = z.object({ id: id.toLowerCase(), ...subtitleUploadFields });
// 单集字幕响应必须包含两级新版本。
const apiEpisodeSubtitleUpload = apiMovieSubtitleUpload.extend({ series_version: version });

// 描述上传工具所需客户端和媒体检查依赖。
export interface UploadDependencies extends LocalMediaDependencies { client: MovieHarborClient }

// 判断上传文件是否位于指定生成目录。
function inside(root: string, path: string) {
  const child = relative(root, path);
  return !isAbsolute(child) && child.split(sep)[0] !== '..';
}

// 上传前检查文件身份、格式和兼容性。
async function checkedVideo(path: string, dependencies: UploadDependencies) {
  const generated = inside(dependencies.config.generatedRoot, path);
  const roots = generated ? [dependencies.config.generatedRoot] : dependencies.config.allowedRoots;
  const inspected = await inspectVideo(path, roots, dependencies.probeMedia, dependencies.buildConversionPlan);
  if (!inspected.compatibility.accepted || !['mp4', 'webm'].includes(inspected.container)) {
    throw new Error('视频格式不符合网站要求，请先调用 convert_video 并单独确认转换');
  }
  const file = await inspectUnchangedMediaFile(path, roots, inspected.identity);
  return { file, generated, mimeType: inspected.container === 'mp4' ? 'video/mp4' as const : 'video/webm' as const };
}

// 预检和远端写入失败时携带可公开的机器码及判定数据，供工具协议保留。
class MediaUploadError extends Error {
  // 只接收本地生成的提示和限定字段，不向客户端传递远端响应正文。
  constructor(message: string, readonly details: { code: string; [key: string]: string | number | null }) {
    super(message);
  }
}

// 本地复验之后、查询目标之前读取完整概览，按本次新文件大小检查卷 0 的保留空间。
async function requireUploadCapacity(fileBytes: number, client: MovieHarborClient): Promise<void> {
  if (!Number.isSafeInteger(fileBytes) || fileBytes < 0) throw new MovieHarborClientError('declared_size_invalid');
  let raw: unknown;
  try {
    raw = await client.json('GET', '/api/admin/system/overview');
  } catch (error) {
    // 认证和限流有独立处理方式。其余读取失败表示未取得容量，不能启动上传。
    if (error instanceof MovieHarborClientError && ['auth_required', 'forbidden', 'rate_limited'].includes(error.code)) {
      throw error;
    }
  }
  const snapshot = getSystemOverviewOutput.safeParse(raw);
  const volume = snapshot.success ? snapshot.data.volumes[0] : undefined;
  const available = volume?.available_bytes ?? null;
  const reserve = volume?.reserve_bytes ?? null;
  if (available === null || reserve === null) {
    throw new MediaUploadError('无法确认媒体卷容量，已停止上传。', {
      code: 'storage_capacity_unavailable', file_bytes: fileBytes, available_bytes: available,
      reserve_bytes: reserve, shortfall_bytes: null,
    });
  }
  // 文件大小来自文件系统，卷字段已经过安全整数校验。使用精确加法和减法计算临界值与缺口。
  const required = BigInt(fileBytes) + BigInt(reserve);
  const shortfall = required > BigInt(available) ? required - BigInt(available) : 0n;
  if (!volume?.accepts_uploads || shortfall > 0n) {
    throw new MediaUploadError('媒体卷暂不接受本次视频上传，请核对可用空间和预留空间。', {
      code: 'storage_space_low', file_bytes: fileBytes, available_bytes: available, reserve_bytes: reserve,
      shortfall_bytes: shortfall <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(shortfall) : null,
    });
  }
}

// 上传前核对目标草稿状态和版本。
function assertDraftTarget(target: { status: string; version: number }, expectedVersion: number, media = '视频') {
  if (target.status === 'archived') throw new Error('目标已归档，请由管理员处理，MCP 不会恢复草稿');
  if (target.status !== 'draft') throw new Error(`只有草稿内容可以上传或替换${media}`);
  if (target.version !== expectedVersion) throw new MovieHarborClientError('version_conflict', 409);
}

// 上传成功后仅清理已登记的生成文件。
async function cleanupAfterUpload(path: string, generated: boolean, dependencies: UploadDependencies) {
  if (!generated) return { generated_file_deleted: false, retained_generated_path: null };
  try {
    await deleteGeneratedFile(path, dependencies.config, dependencies.credentialDirectory);
    return { generated_file_deleted: true, retained_generated_path: null };
  } catch {
    return { generated_file_deleted: false, retained_generated_path: path };
  }
}

// 描述上传前校验通过的视频及元数据。
type CheckedVideo = Awaited<ReturnType<typeof checkedVideo>>;

// 将文件检查和实时容量核验编排为只读工作流。所有写入仍由确认后的调用方执行一次。
async function prepareVideo(path: string, dependencies: UploadDependencies) {
  const state = Annotation.Root({ path: Annotation<string>(), checked: Annotation<CheckedVideo>() });
  const capacity = tool(async ({bytes}) => {
    await requireUploadCapacity(bytes, dependencies.client);
    return 'ok';
  }, { name:'verify_upload_capacity', description:'按已检查文件的实际大小核验可写空间', schema:z.object({bytes:z.number().int().nonnegative()}) });
  const workflow = new StateGraph(state)
    .addNode('inspect', async ({path}) => ({checked:await checkedVideo(path, dependencies)}))
    .addNode('capacity', async ({checked}) => { await capacity.invoke({bytes:checked.file.identity.size}); return {}; })
    .addEdge(START, 'inspect').addEdge('inspect', 'capacity').addEdge('capacity', END).compile();
  return (await workflow.invoke({path})).checked;
}

// 上传可能已进入提交阶段时保留结果不确定性，并提示调用方复查对应媒体与版本。
function uploadWriteError(error: unknown, media: '视频' | '字幕', generated = false) {
  const known = error instanceof MovieHarborClientError ? error : undefined;
  const uncertain = !known || error instanceof UploadFileChangedAfterSendError
    || ['network_error', 'timeout', 'response_too_large', 'server_error'].includes(known.code);
  const code = uncertain ? 'write_result_unknown' : known.code;
  const review = media === '字幕'
    ? '请在管理后台打开目标电影或单集，核对已保存的字幕，再重新查询目标版本后决定是否重试。'
    : '请重新查询目标视频和版本。';
  let message = uncertain ? `${media}写入结果待确认，${review}` : known.message;
  if (code === 'invalid_response') message += `，写入结果待确认，${review}`;
  if (media === '字幕') {
    if (code === 'validation_error' || code === 'unsupported_media') {
      message = '字幕未通过校验，请选择有效的 UTF-8 WebVTT（.vtt）、SSA（.ssa）或 ASS（.ass）文件。';
    } else if (code === 'media_replace_outcome_unknown') {
      message = `服务端无法确认字幕写入结果，${review}`;
    } else if (code === 'media_replace_finalization_failed') {
      message = `服务端已提交字幕写入，但收尾失败，${review}`;
    }
  }
  if (generated) message += ' 生成文件已保留，请核对目标后再决定是否重试。';
  return new MediaUploadError(message, { code });
}

// 上传已检查文件并校验响应后处理生成文件。
async function uploadFile<T>(checked: CheckedVideo, endpoint: string, dependencies: UploadDependencies,
  parser: (value: unknown, checked: Awaited<ReturnType<typeof checkedVideo>>) => T) {
  let response: T;
  try {
    // 写请求只发一次，成功响应的 MIME、字节数和版本必须与本次操作相符。
    const raw = await dependencies.client.upload(endpoint, checked.file, checked.mimeType);
    response = parser(raw, checked);
  } catch (error) {
    throw uploadWriteError(error, '视频', checked.generated);
  }
  // 仅在服务端结果通过校验后清理生成文件；失败时保留文件供重试。
  return { response, ...(await cleanupAfterUpload(checked.file.realPath, checked.generated, dependencies)) };
}

// 确认入库后上传或替换指定电影视频。
export async function uploadMovieVideo(input: unknown, dependencies: UploadDependencies, replace = false) {
  const parsed = (replace ? replaceMovieVideoInput : uploadMovieVideoInput).parse(input);
  // 本地兼容性先通过才查询远端；远端草稿、版本与替换意图全部匹配后才上传。
  const checked = await prepareVideo(parsed.path, dependencies);
  const movie = parseApi(apiMovie, await dependencies.client.json('GET', `/api/admin/movies/${parsed.movie_id}`));
  if (movie.id !== parsed.movie_id) throw new MovieHarborClientError('invalid_response');
  assertDraftTarget(movie, parsed.version);
  if (!replace && movie.video) throw new Error('目标已有视频，请改用 replace_movie_video 并明确确认替换');
  if (replace && !movie.video) throw new Error('目标没有视频，请改用 upload_movie_video');
  const result = await uploadFile(checked, `/api/admin/media/movies/${parsed.movie_id}/video?version=${parsed.version}`,
    dependencies, (value, checked) => {
      // 电影替换会创建新媒体。核对规范 UUID、文件和版本后才允许清理生成文件。
      const response = parseApi(apiMovieUpload, value);
      if (response.id === movie.video?.id.toLowerCase() || response.mime_type !== checked.mimeType || response.byte_size !== checked.file.identity.size
        || response.version !== parsed.version + 1) throw new MovieHarborClientError('invalid_response');
      return response;
    });
  return toolResult(movieUploadOutput, { id: parsed.movie_id, version: result.response.version, media_id: result.response.id,
    mime_type: result.response.mime_type, byte_size: result.response.byte_size, generated_file_deleted: result.generated_file_deleted,
    retained_generated_path: result.retained_generated_path, next_actions: ['transition_content_lifecycle'] },
  replace ? '电影视频已明确替换；发布仍需单独确认。' : '电影视频已上传；发布仍需单独确认。');
}

// 确认入库后上传或替换指定单集视频。
export async function uploadEpisodeVideo(input: unknown, dependencies: UploadDependencies, replace = false) {
  const parsed = (replace ? replaceEpisodeVideoInput : uploadEpisodeVideoInput).parse(input);
  // 先拒绝不兼容本地文件，再确认目标单集归属和版本，避免写入错误层级。
  const checked = await prepareVideo(parsed.path, dependencies);
  const detailPath = `/api/admin/series/${parsed.series_id}/seasons/${parsed.season_id}/episodes/${parsed.episode_id}`;
  const envelope = parseApi(apiEpisodeEnvelope, await dependencies.client.json('GET', detailPath));
  const episode = envelope.episode;
  assertEpisodeIdentity(envelope, parsed);
  assertDraftTarget(episode, parsed.version);
  if (!replace && episode.video) throw new Error('目标已有视频，请改用 replace_episode_video 并明确确认替换');
  if (replace && !episode.video) throw new Error('目标没有视频，请改用 upload_episode_video');
  const result = await uploadFile(checked, `/api/admin/media/episodes/${parsed.episode_id}/video?version=${parsed.version}&series_version=${envelope.series_version}`,
    dependencies, (value, checked) => {
      // 单集替换也会创建新媒体。新旧 UUID、媒体元数据或两级版本异常时保留生成文件。
      const response = parseApi(apiEpisodeUpload, value);
      if (response.id === episode.video?.id.toLowerCase() || response.mime_type !== checked.mimeType || response.byte_size !== checked.file.identity.size
        || response.version !== parsed.version + 1 || response.series_version !== envelope.series_version + 1) {
        throw new MovieHarborClientError('invalid_response');
      }
      return response;
    });
  return toolResult(episodeUploadOutput, { id: parsed.episode_id, version: result.response.version,
    series_version: result.response.series_version, media_id: result.response.id, mime_type: result.response.mime_type,
    byte_size: result.response.byte_size, generated_file_deleted: result.generated_file_deleted,
    retained_generated_path: result.retained_generated_path, next_actions: ['transition_content_lifecycle'] },
  replace ? '单集视频已明确替换；发布仍需单独确认。' : '单集视频已上传；发布仍需单独确认。');
}

// 用真实路径的扩展名选择管理上传使用的规范字幕类型。
const subtitleMimeTypes = new Map([
  ['.vtt', 'text/vtt'], ['.ssa', 'text/x-ssa'], ['.ass', 'text/x-ass'],
]);

// 上传前记录允许目录内的字幕文件身份和对应 MIME，字幕内容由管理 API 校验。
async function checkedSubtitle(path: string, roots: string[]) {
  const file = await inspectAllowedFile(path, roots);
  // multipart 使用真实路径的文件名，扩展名必须与实际发出的文件名一致。
  const extension = extname(file.realPath).toLowerCase();
  const mimeType = subtitleMimeTypes.get(extension);
  if (!mimeType) throw new Error('字幕文件必须使用 .vtt、.ssa 或 .ass 扩展名');
  if (file.identity.size === 0) throw new Error('字幕文件不能为空');
  if (file.identity.size > 5 * 1024 * 1024) throw new Error('字幕文件不能超过 5 MiB');
  return { file, mimeType };
}

// 记录字幕上传前验证过的文件及其规范 MIME，供流式写入和结果核对使用。
type CheckedSubtitle = Awaited<ReturnType<typeof checkedSubtitle>>;

// 在转换生命周期前核对版本和字幕槽位，避免误下架或覆盖已有字幕。
function assertSubtitleTarget(target: { version: number; subtitle: { id: string } | null },
  expectedVersion: number, replace: boolean) {
  if (target.version !== expectedVersion) throw new MovieHarborClientError('version_conflict', 409);
  if (target.subtitle && !replace) throw new Error('目标已有字幕，替换须明确确认并设置 replace: true');
  if (!target.subtitle && replace) throw new Error('目标没有字幕，请作为首次上传确认');
}

// 非草稿目标先复核本地文件，再执行已由上传确认授权的生命周期转换。
async function prepareSubtitleDraft(
  target: { status: string; version: number }, checked: CheckedSubtitle, roots: string[],
  toDraft: () => ReturnType<typeof transitionContentLifecycle>, seriesVersion?: number,
) {
  if (target.status === 'draft') return { version: target.version, seriesVersion, transitioned: false };
  await revalidateAllowedFile(checked.file, roots);
  // 复用生命周期工具的归档顺序、并发校验及失败回查，成功后才允许发送文件。
  const result = (await toDraft()).structuredContent;
  if (result.status !== 'draft') throw new MovieHarborClientError('invalid_response');
  return { version: result.version,
    seriesVersion: result.content_type === 'episode' ? result.series_version : undefined, transitioned: true };
}

// 流式提交已检查的文件，复核资产身份、格式、原字节数和版本后再返回写入结果。
async function uploadSubtitle<T extends z.output<typeof apiMovieSubtitleUpload>>(
  client: MovieHarborClient, endpoint: string, checked: CheckedSubtitle, previousSubtitle: { id: string } | null,
  draft: Awaited<ReturnType<typeof prepareSubtitleDraft>>,
  parseResponse: (response: unknown) => T,
) {
  try {
    // 客户端会复验本地文件身份，后端锁内复核目标版本；不重复提交结果不明的上传。
    const uploaded = parseResponse(await client.upload(endpoint, checked.file, checked.mimeType));
    if (uploaded.id === previousSubtitle?.id || uploaded.mime_type !== checked.mimeType
      || uploaded.byte_size !== checked.file.identity.size || uploaded.version !== draft.version + 1) {
      throw new MovieHarborClientError('invalid_response');
    }
    return uploaded;
  } catch (error) {
    const failure = uploadWriteError(error, '字幕');
    if (!draft.transitioned) throw failure;
    // 下架已经成功。上传失败时记录写入前最后确认的草稿版本，避免调用方误以为仍在线。
    throw new MediaUploadError(`目标已转为草稿。${failure.message}`, {
      ...failure.details, last_confirmed_status: 'draft', last_confirmed_version: draft.version,
      ...(draft.seriesVersion === undefined ? {} : { last_confirmed_series_version: draft.seriesVersion }),
    });
  }
}

// 确认上传电影字幕后，核对字幕槽位、按需转草稿并上传。
async function uploadMovieSubtitle(input: unknown, dependencies: UploadDependencies) {
  const parsed = uploadMovieSubtitleInput.parse(input);
  const { client, config } = dependencies;
  // 本地扩展名和路径先通过检查，才读取远端快照并判断首次上传或替换。
  const checked = await checkedSubtitle(parsed.path, config.allowedRoots);
  const target = parseApi(apiMovieSubtitleTarget, await client.json('GET', `/api/admin/movies/${parsed.movie_id}`));
  if (target.id !== parsed.movie_id) throw new MovieHarborClientError('invalid_response');
  assertSubtitleTarget(target, parsed.version, parsed.replace);
  const draft = await prepareSubtitleDraft(target, checked, config.allowedRoots, () => transitionContentLifecycle({
    content_type: 'movie', content_id: parsed.movie_id, target_status: 'draft', version: parsed.version, confirmed: true,
  }, client));
  const endpoint = `/api/admin/media/movies/${parsed.movie_id}/subtitle?version=${draft.version}`;
  const { id: media_id, ...result } = await uploadSubtitle(client, endpoint, checked, target.subtitle, draft,
    // 检查后端是否返回了字幕媒体元数据，再把新版本交给调用方。
    response => parseApi(apiMovieSubtitleUpload, response));
  return toolResult(movieSubtitleOutput, { id: parsed.movie_id, media_id, ...result },
    `${draft.transitioned ? '电影已转为草稿。' : ''}电影字幕已${parsed.replace ? '替换' : '上传'}。发布仍需单独确认。`);
}

// 确认上传单集字幕后，校验完整归属、单集版本及用户确认的父剧集版本。
async function uploadEpisodeSubtitle(input: unknown, dependencies: UploadDependencies) {
  const parsed = uploadEpisodeSubtitleInput.parse(input);
  const { client, config } = dependencies;
  // 先验证本地字幕，再请求单集快照，避免为不可上传的文件读取远端目标。
  const checked = await checkedSubtitle(parsed.path, config.allowedRoots);
  const detailPath = `/api/admin/series/${parsed.series_id}/seasons/${parsed.season_id}/episodes/${parsed.episode_id}`;
  // 详情接口验证层级，响应归属或任一版本不一致都不能继续上传。
  const target = parseApi(apiEpisodeSubtitleTarget, await client.json('GET', detailPath));
  assertEpisodeIdentity(target, parsed);
  assertSubtitleTarget(target.episode, parsed.version, parsed.replace);
  if (target.series_version !== parsed.series_version) throw new MovieHarborClientError('version_conflict', 409);
  const draft = await prepareSubtitleDraft(target.episode, checked, config.allowedRoots, () => transitionContentLifecycle({
    content_type: 'episode', content_id: parsed.episode_id, series_id: parsed.series_id, season_id: parsed.season_id,
    target_status: 'draft', version: parsed.version, confirmed: true,
  }, client, parsed.series_version), parsed.series_version);
  const seriesVersion = draft.seriesVersion;
  if (seriesVersion === undefined) throw new MovieHarborClientError('invalid_response');
  const endpoint = `/api/admin/media/episodes/${parsed.episode_id}/subtitle?version=${draft.version}&series_version=${seriesVersion}`;
  const { id: media_id, ...result } = await uploadSubtitle(client, endpoint, checked, target.episode.subtitle, draft, response => {
    // 父版本和单集版本都应推进一次，任一版本意外跳变需要重新查询。
    const uploaded = parseApi(apiEpisodeSubtitleUpload, response);
    if (uploaded.series_version !== seriesVersion + 1) throw new MovieHarborClientError('invalid_response');
    return uploaded;
  });
  return toolResult(episodeSubtitleOutput, { id: parsed.episode_id, media_id, ...result },
    `${draft.transitioned ? '单集已转为草稿。' : ''}单集字幕已${parsed.replace ? '替换' : '上传'}。发布仍需单独确认。`);
}

// 将上传错误的稳定代码和容量数字送入 MCP，文件系统异常仅显示安全消息。
async function uploadResult(operation: Promise<ReturnType<typeof toolResult>>): Promise<CallToolResult> {
  try {
    return await operation;
  } catch (error) {
    if (error instanceof MediaUploadError) {
      return { isError: true, content: [{ type: 'text', text: error.message }], structuredContent: error.details };
    }
    if (error instanceof MaintenanceFailure) {
      return { isError: true, content: [{ type: 'text', text: error.message }],
        structuredContent: { code: error.code, ...error.details } };
    }
    // 文件系统异常含本地路径，先替换为固定错误；协议只暴露可信中文说明和机器码。
    const failure = error instanceof Error && 'syscall' in error ? new MovieHarborClientError('file_changed') : error;
    if (failure instanceof MovieHarborClientError) {
      return { isError: true, content: [{ type: 'text', text: failure.message }], structuredContent: { code: failure.code } };
    }
    throw error;
  }
}

// 构建服务器时注册上传和明确替换工具。
export function registerUploadTools(server: ToolRegistry, dependencies: UploadDependencies) {
  // 注册 upload_movie_video：携带入库确认 confirmed: true 后向空电影视频槽流式上传兼容文件；发布仍需独立确认。
  server.registerTool('upload_movie_video', { description:'携带入库确认 confirmed: true 后向空电影视频槽流式上传兼容文件；发布仍需独立确认。',inputSchema:uploadMovieVideoInput,outputSchema:movieUploadOutput,annotations:writeAnnotations }, input => uploadResult(uploadMovieVideo(input, dependencies)));
  // 注册 replace_movie_video：携带入库确认 confirmed: true 后流式替换电影视频，入库计划必须列明替换副作用；发布仍需独立确认。
  server.registerTool('replace_movie_video', { description:'携带入库确认 confirmed: true 后流式替换电影视频，入库计划必须列明替换副作用；发布仍需独立确认。',inputSchema:replaceMovieVideoInput,outputSchema:movieUploadOutput,annotations:destructiveAnnotations }, input => uploadResult(uploadMovieVideo(input, dependencies, true)));
  // 注册 upload_episode_video：携带入库确认 confirmed: true 后向空单集视频槽流式上传兼容文件；发布仍需独立确认。
  server.registerTool('upload_episode_video', { description:'携带入库确认 confirmed: true 后向空单集视频槽流式上传兼容文件；发布仍需独立确认。',inputSchema:uploadEpisodeVideoInput,outputSchema:episodeUploadOutput,annotations:writeAnnotations }, input => uploadResult(uploadEpisodeVideo(input, dependencies)));
  // 注册 replace_episode_video：携带入库确认 confirmed: true 后流式替换单集视频，入库计划必须列明替换副作用；发布仍需独立确认。
  server.registerTool('replace_episode_video', { description:'携带入库确认 confirmed: true 后流式替换单集视频，入库计划必须列明替换副作用；发布仍需独立确认。',inputSchema:replaceEpisodeVideoInput,outputSchema:episodeUploadOutput,annotations:destructiveAnnotations }, input => uploadResult(uploadEpisodeVideo(input, dependencies, true)));
  // 字幕工具同时支持首次上传和永久替换旧字幕，协议属性提示潜在替换影响。
  server.registerTool('upload_movie_subtitle', {
    description: '上传本地 WebVTT、SSA 或 ASS 字幕。非草稿电影会先自动转为草稿，已发布时先归档。已有字幕时须明确设置 replace: true。上传后保留草稿，发布仍需单独确认。',
    inputSchema: uploadMovieSubtitleInput,
    outputSchema: movieSubtitleOutput,
    annotations: destructiveAnnotations,
  }, input => uploadResult(uploadMovieSubtitle(input, dependencies)));
  // 单集工具携带完整归属和两级版本，响应交付更新后的版本供后续操作使用。
  server.registerTool('upload_episode_subtitle', {
    description: '上传本地 WebVTT、SSA 或 ASS 字幕。非草稿单集会先自动转为草稿，已发布时先归档。整剧状态不变。已有字幕时须明确设置 replace: true。上传后保留草稿，发布仍需单独确认。',
    inputSchema: uploadEpisodeSubtitleInput,
    outputSchema: episodeSubtitleOutput,
    annotations: destructiveAnnotations,
  }, input => uploadResult(uploadEpisodeSubtitle(input, dependencies)));
}
