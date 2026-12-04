#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C

# 发布失败时给出可读原因，避免后续任务使用未验证的结果。
fail() {
  printf '%s\n' "$*" >&2
  exit 1
}

# 只接受现有命名规则内且可定位到 main 历史的版本标签。
resolve_tag() {
  local tag=$1
  [[ "$tag" =~ ^v[A-Za-z0-9][A-Za-z0-9._-]{0,115}$ ]] || fail "Expected a release tag starting with v: $tag"
  commit=$(git rev-parse --verify "refs/tags/${tag}^{commit}") || fail "Tag does not exist: $tag"
  git merge-base --is-ancestor "$commit" refs/remotes/origin/main || fail "$tag does not point to main history"
  version=${tag#v}
}

# 打包前等待同一提交的 main 推送检查，拒绝缺失或跳过的必需任务。
wait_for_ci() {
  local runs run_id status details attempt
  for ((attempt = 1; attempt <= 12; attempt++)); do
    runs=$(gh run list --workflow ci.yml --branch main --event push --commit "$commit" --limit 1 --json databaseId,status)
    run_id=$(jq -r '.[0].databaseId // empty' <<<"$runs")
    [[ -z "$run_id" ]] || break
    sleep 5
  done
  [[ -n "$run_id" ]] || fail "No main CI push run found for $commit"
  status=$(jq -r '.[0].status' <<<"$runs")
  if [[ "$status" != completed ]]; then
    # CI 排队或运行中时等待结束，失败会直接阻止构建。
    gh run watch "$run_id" --exit-status --interval 20 >&2
  fi
  details=$(gh run view "$run_id" --json event,headBranch,headSha,status,conclusion,jobs,url)
  jq -e --arg commit "$commit" '
    .event == "push" and .headBranch == "main" and .headSha == $commit
    and .status == "completed" and .conclusion == "success"
    and ([.jobs[].name] | (index("前端、MCP 与工具契约") != null)
      and (index("Rust 与 PostgreSQL") != null) and (index("隔离 Compose 与浏览器验收") != null))
    and (.jobs | all(.status == "completed" and .conclusion == "success"))
  ' <<<"$details" >/dev/null || fail "Main CI has not passed all checks for $commit"
  jq -r '.url // empty' <<<"$details" >&2
}

# 通过发布列表查找同名 Release，包含只有具备权限的调用方可见的草稿。
find_release() {
  gh api "repos/${GH_REPO}/releases?per_page=100" --paginate --slurp |
    jq -c --arg tag "$tag" '[.[][] | select(.tag_name == $tag)] | if length <= 1 then .[0] else error("Multiple releases for tag") end'
}

# 在复用或验收附件时，确认 GitHub 已上传同名文件且 SHA-256 与本地一致。
release_asset_matches() {
  local asset=$1 records=$2 digest
  digest=$(sha256sum -- "$asset") || return 1
  jq -e --arg asset "$asset" --arg digest "sha256:${digest%% *}" '
    [.[] | select(.name == $asset and .state == "uploaded" and .digest == $digest)] | length == 1
  ' <<<"$records" >/dev/null
}

# 创建或更新草稿前检查本地附件，上传后逐个比对 GitHub 记录的摘要。
upload_draft() {
  local artifact_dir=$1 template_dir asset checksum existing release_id uploaded uploaded_assets arch recorded attempt
  local assets=() missing=()
  template_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
  cd -- "$artifact_dir"
  for arch in amd64 arm64; do
    asset="movie-harbor-offline-linux-${arch}-${version}.tar.gz"
    [[ -s "$asset" && -s "$asset.sha256" ]] || fail "Missing archive or checksum: $asset"
    checksum=$(sha256sum -- "$asset")
    [[ $(<"$asset.sha256") == "$checksum" ]] || fail "Checksum mismatch: $asset"
    assets+=("$asset" "$asset.sha256")
  done

  existing=$(find_release)
  if [[ "$existing" == null ]]; then
    # 仅为新草稿写入模板，既有草稿可以保留人工编辑的发布说明。
    sed -e "s|@REPOSITORY@|$GH_REPO|g" -e "s|@TAG@|$tag|g" -e "s|@VERSION@|$version|g" \
      "$template_dir/release-draft-notes.md" |
      gh release create "$tag" --verify-tag --draft --title "Movie Harbor $tag" --notes-file -
    # 新草稿可能尚未出现在 Release 列表里，等待列表同步，不重复创建。
    for ((attempt = 1; attempt <= 6; attempt++)); do
      existing=$(find_release)
      [[ "$existing" == null ]] || break
      if (( attempt < 6 )); then sleep 2; fi
    done
    [[ "$existing" != null ]] || fail "Created draft is not yet visible for $tag; rerun the failed job"
  fi
  jq -e '.draft == true' <<<"$existing" >/dev/null || fail "Refusing to modify a published release: $tag"
  release_id=$(jq -er '.id' <<<"$existing")
  # 重试仅补传缺失的附件。已上传的同名附件必须与本次构建完全一致。
  for asset in "${assets[@]}"; do
    recorded=$(jq -c --arg asset "$asset" '[.assets[] | select(.name == $asset)] | .[0:1]' <<<"$existing")
    if [[ "$recorded" == '[]' ]]; then
      missing+=("$asset")
    else
      release_asset_matches "$asset" "$recorded" || fail "Existing asset differs from this build: $asset"
    fi
  done
  if (( ${#missing[@]} > 0 )); then
    # 写入前重新确认原草稿仍待审核，上传不覆盖已有附件。
    uploaded=$(gh api "repos/${GH_REPO}/releases/$release_id")
    jq -e --arg tag "$tag" '.draft == true and .tag_name == $tag' <<<"$uploaded" >/dev/null || fail "Draft changed: $tag"
    gh release upload "$tag" "${missing[@]}"
  fi
  uploaded=$(gh api "repos/${GH_REPO}/releases/$release_id")
  jq -e --arg tag "$tag" '.draft == true and .tag_name == $tag' <<<"$uploaded" >/dev/null || fail "Draft changed: $tag"
  uploaded_assets=$(jq -c '.assets' <<<"$uploaded")
  for asset in "${assets[@]}"; do
    release_asset_matches "$asset" "$uploaded_assets" || fail "Could not verify uploaded asset: $asset"
  done
  jq -r '.html_url // empty' <<<"$uploaded"
}

[[ ${GH_REPO:-} =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || fail "Set GH_REPO to the owner and repository"
tag=${2:-}
case ${1:-} in
  check)
    resolve_tag "$tag"
    if [[ -n ${3:-} ]]; then
      event_commit=$(git rev-parse --verify "${3}^{commit}") || fail "Invalid push commit"
      [[ "$event_commit" == "$commit" ]] || fail "Tag has changed since it was pushed: $tag"
    fi
    wait_for_ci
    printf 'tag=%s\nversion=%s\ncommit=%s\n' "$tag" "$version" "$commit"
    ;;
  draft)
    resolve_tag "$tag"
    [[ "$commit" == "${3:-}" ]] || fail "Tag has changed since the build: $tag"
    upload_draft "${4:?Missing artifact directory}"
    ;;
  *) fail "Usage: $0 check TAG [PUSH_SHA] | draft TAG COMMIT ARTIFACT_DIR" ;;
esac
