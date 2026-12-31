#!/usr/bin/env bash
# Checks out (or initializes) the orphan `release-meta` branch, syncs release metadata
# via sync-release-meta.py, commits if changed, and pushes once.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
META_BRANCH="${META_BRANCH:-release-meta}"
WORK_DIR="${META_WORK_DIR:-meta-branch}"
SERVER_URL="${GITHUB_SERVER_URL:-https://github.com}"
SERVER_URL="${SERVER_URL%/}"
REPOSITORY="${GITHUB_REPOSITORY:-GDNDZZK/ref}"
REMOTE_URL="${SERVER_URL}/${REPOSITORY}.git"

if [[ -z "${GITHUB_TOKEN:-}" ]]; then
  echo "::error::GITHUB_TOKEN is required to publish ${META_BRANCH}" >&2
  exit 1
fi

AUTH_B64="$(printf 'x-access-token:%s' "${GITHUB_TOKEN}" | base64 | tr -d '\r\n')"
if [[ -n "${GITHUB_ACTIONS:-}" ]]; then
  printf '::add-mask::%s\n' "${AUTH_B64}"
fi

git_remote() {
  git -c "http.${SERVER_URL}/.extraheader=AUTHORIZATION: basic ${AUTH_B64}" "$@"
}

prepare_worktree() {
  mkdir -- "${WORK_DIR}"
  git -C "${WORK_DIR}" init -q
  git -C "${WORK_DIR}" remote add origin "${REMOTE_URL}"

  local ls_rc=0
  git_remote ls-remote --exit-code --heads "${REMOTE_URL}" "${META_BRANCH}" >/dev/null 2>&1 || ls_rc=$?
  if [[ "${ls_rc}" -eq 0 ]]; then
    git_remote -C "${WORK_DIR}" fetch --depth=1 origin "refs/heads/${META_BRANCH}"
    git -C "${WORK_DIR}" checkout -q -B "${META_BRANCH}" FETCH_HEAD
  elif [[ "${ls_rc}" -eq 2 ]]; then
    echo "Remote branch '${META_BRANCH}' does not exist yet; creating orphan branch."
    git -C "${WORK_DIR}" checkout -q --orphan "${META_BRANCH}"
  else
    echo "::error::Failed to query remote branch '${META_BRANCH}' (git ls-remote exit ${ls_rc})" >&2
    return "${ls_rc}"
  fi
}

prepare_worktree
python3 "${SCRIPT_DIR}/sync-release-meta.py" --output-dir "${WORK_DIR}"

git -C "${WORK_DIR}" add -A
status=$(git -C "${WORK_DIR}" status --porcelain) || {
  rc=$?
  echo "::error::Failed to inspect '${META_BRANCH}' before commit (git status exit ${rc})" >&2
  exit "${rc}"
}
if [[ -z "$status" ]]; then
  echo "No release metadata changes detected; skipping commit and push."
  exit 0
fi

git -C "${WORK_DIR}" \
  -c user.name="github-actions[bot]" \
  -c user.email="41898282+github-actions[bot]@users.noreply.github.com" \
  commit -m "chore(release-meta): sync release metadata"

git_remote -C "${WORK_DIR}" push origin "HEAD:refs/heads/${META_BRANCH}"
echo "Successfully pushed '${META_BRANCH}'."
