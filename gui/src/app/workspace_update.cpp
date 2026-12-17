// Built-in updater state, release notes, post-update auto-open, and graceful view save/restore.
#include "app/workspace.h"

#include "client/instance_files.h"
#include "client/result.h"
#include "session/blocks.h"
#include "workspace/toast_text.h"

#include <QCoreApplication>
#include <QDateTime>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLoggingCategory>
#include <QMetaObject>
#include <QPointer>
#include <QRegularExpression>
#include <QSaveFile>

#include <algorithm>
#include <utility>

using refgui::client::Result;
using namespace Qt::StringLiterals;

namespace
{

Q_LOGGING_CATEGORY(lcWorkspaceUpdate, "refgui.app.workspace.update")

constexpr qint64 ViewSnapshotTtlMs = 10 * 60 * 1000;        // 10 minutes
constexpr qint64 PostUpdateClaimTtlMs = 5 * 60 * 1000;      // 5 minutes
constexpr qint64 MaxFutureSkewMs = 60 * 1000;               // 1 minute
QVariantMap updateStatusToMap(const refgui::proto::UpdateStatusInfo& status)
{
	QVariantMap map;
	map.insert(u"currentVersion"_s, status.currentVersion);
	map.insert(u"isReleaseBuild"_s, status.isReleaseBuild);
	map.insert(u"releaseTarget"_s, status.releaseTarget.value_or(QString()));
	map.insert(u"latestVersion"_s, status.latestVersion.value_or(QString()));
	map.insert(u"latestTag"_s, status.latestTag.value_or(QString()));
	map.insert(u"latestUrl"_s, status.latestUrl.value_or(QString()));
	map.insert(u"latestPrerelease"_s, status.latestPrerelease);
	map.insert(u"hasUpdate"_s, status.hasUpdate);
	map.insert(u"canApplyUpdate"_s, status.canApplyUpdate);
	map.insert(u"cannotApplyReason"_s, status.cannotApplyReason.value_or(QString()));
	map.insert(u"phase"_s, status.phase);
	map.insert(u"downloadedBytes"_s, static_cast<qint64>(status.downloadedBytes));
	map.insert(u"totalBytes"_s, status.totalBytes.has_value() ? QVariant(static_cast<qint64>(*status.totalBytes)) : QVariant());
	map.insert(u"error"_s, status.error.value_or(QString()));
	map.insert(u"checkedAt"_s, status.checkedAt.has_value() ? QVariant(*status.checkedAt) : QVariant());
	map.insert(u"justUpdatedFrom"_s, status.justUpdatedFrom.value_or(QString()));
	return map;
}

QVariantMap releaseSummaryToMap(const refgui::proto::ReleaseSummary& release)
{
	QVariantMap map;
	map.insert(u"tag"_s, release.tag);
	map.insert(u"name"_s, release.name);
	map.insert(u"body"_s, release.body);
	map.insert(u"publishedAt"_s, release.publishedAt);
	map.insert(u"htmlUrl"_s, release.htmlUrl);
	map.insert(u"prerelease"_s, release.prerelease);
	map.insert(u"isCurrent"_s, release.isCurrent);
	map.insert(u"hasMatchingAsset"_s, release.hasMatchingAsset);
	return map;
}

bool isPrereleaseVersion(const QString& version)
{
	const QString trimmed = version.trimmed();
	const qsizetype plusIdx = trimmed.indexOf(u'+');
	const QString core = plusIdx >= 0 ? trimmed.left(plusIdx) : trimmed;
	const qsizetype dashIdx = core.indexOf(u'-');
	if(dashIdx < 0)
	{
		return false;
	}
	const QString prerelease = core.sliced(dashIdx + 1).toLower();
	if(prerelease.isEmpty())
	{
		return false;
	}
	return prerelease != u"dev"_s && !prerelease.startsWith(u"dev."_s);
}

QString sanitizeVersionToken(const QString& raw)
{
	static const QRegularExpression invalidChars(u"[^A-Za-z0-9._-]+"_s);
	QString token = raw.trimmed();
	token.replace(invalidChars, u"_"_s);
	return token.isEmpty() ? u"unknown"_s : token;
}

bool tryClaimPostUpdateNotesFile(const QString& fromVersion, const QString& toVersion)
{
	const QString dirPath = refgui::client::stateDirectory();
	QDir dir(dirPath);
	if(!dir.exists() && !dir.mkpath(u"."_s))
	{
		return true; // fall back to server-side ack_updated if state dir is unavailable
	}

	const qint64 nowMs = QDateTime::currentMSecsSinceEpoch();
	const QFileInfoList existing = dir.entryInfoList({u"gui-update-notes-claim-*.lock"_s}, QDir::Files);
	for(const QFileInfo& info : existing)
	{
		const qint64 ageMs = nowMs - info.lastModified().toMSecsSinceEpoch();
		if(ageMs > PostUpdateClaimTtlMs)
		{
			QFile::remove(info.absoluteFilePath());
		}
	}

	const QString lockName = u"gui-update-notes-claim-%1-%2.lock"_s.arg(sanitizeVersionToken(fromVersion), sanitizeVersionToken(toVersion));
	const QString lockPath = dir.filePath(lockName);
	QFile lockFile(lockPath);
	if(!lockFile.open(QIODevice::WriteOnly | QIODevice::NewOnly))
	{
		return false;
	}
	const QByteArray payload = QString(u"%1:%2\n"_s).arg(QCoreApplication::applicationPid()).arg(nowMs).toUtf8();
	lockFile.write(payload);
	lockFile.close();
	return true;
}

} // namespace

QVariantList Workspace::parseRichContent(const QString& markdown) const
{
	return refgui::session::buildRichSegments(markdown);
}

QVariantMap Workspace::updateStatus() const
{
	return updateStatusToMap(m_updateStatus);
}

bool Workspace::updateBusy() const
{
	if(m_updateCheckInFlight || m_updateApplyInFlight)
	{
		return true;
	}
	const QString& phase = m_updateStatus.phase;
	return phase == u"checking"_s
	       || phase == u"downloading"_s
	       || phase == u"verifying"_s
	       || phase == u"extracting"_s
	       || phase == u"applying"_s;
}

bool Workspace::updateChecking() const
{
	return m_updateCheckInFlight || m_updateStatus.phase == u"checking"_s;
}

void Workspace::resetReleasesState()
{
	++m_releasesGeneration;
	const bool changed = !m_releases.isEmpty()
		|| m_releasesLoaded
		|| m_releasesLoadedIncludePrerelease
		|| m_releasesLoading
		|| m_releasesLoadingIncludePrerelease
		|| m_releasesIncludePrerelease
		|| !m_releasesUseDefaultFilter
		|| !m_releasesError.isEmpty();
	m_releases.clear();
	m_releasesLoaded = false;
	m_releasesLoadedIncludePrerelease = false;
	m_releasesLoading = false;
	m_releasesLoadingIncludePrerelease = false;
	m_releasesIncludePrerelease = false;
	m_releasesUseDefaultFilter = true;
	m_releasesError.clear();
	clearReleaseDetail();
	if(changed)
	{
		emit releasesChanged();
	}
}

void Workspace::resetUpdateState()
{
	++m_updateGeneration;
	m_updateStatus = {};
	m_updateCheckInFlight = false;
	m_updateApplyInFlight = false;
	m_updateApplying = false;
	m_postUpdateHandled = false;
	m_postUpdateClaimInFlight = false;
	emit updateStatusChanged();
	emit updateApplyingChanged();
	resetReleasesState();
}

void Workspace::fetchUpdateStatus()
{
	if(m_readOnly || !m_connection.isConnected())
	{
		return;
	}
	runFetchUpdateStatus(m_updateGeneration);
}

QCoro::Task<> Workspace::runFetchUpdateStatus(int generation)
{
	const QPointer<Workspace> self(this);
	const Result<refgui::proto::UpdateStatusInfo> result = co_await m_connection.backend().client().getUpdateStatus();
	if(!self || generation != self->m_updateGeneration || !result)
	{
		co_return;
	}
	self->applyUpdateStatus(*result);
}

void Workspace::checkForUpdates(bool force)
{
	const std::optional<bool> includePrerelease = isPrereleaseVersion(effectiveCurrentVersion()) ? std::optional<bool>(true) : std::nullopt;
	startCheckForUpdates(force, includePrerelease);
}

void Workspace::checkForUpdatesWithPrerelease(bool force, bool includePrerelease)
{
	startCheckForUpdates(force, std::optional<bool>(includePrerelease));
}

void Workspace::startCheckForUpdates(bool force, std::optional<bool> includePrerelease)
{
	if(m_readOnly || !m_connection.isConnected() || updateBusy())
	{
		return;
	}
	m_updateCheckInFlight = true;
	emit updateStatusChanged();
	runCheckUpdate(force, includePrerelease, m_updateGeneration);
}

QCoro::Task<> Workspace::runCheckUpdate(bool force, std::optional<bool> includePrerelease, int generation)
{
	const QPointer<Workspace> self(this);
	const int startReleasesGeneration = m_releasesGeneration;
	const Result<refgui::proto::CheckUpdateResult> result = co_await m_connection.backend().client().checkUpdate(force, includePrerelease);
	if(!self || generation != self->m_updateGeneration)
	{
		co_return;
	}
	self->m_updateCheckInFlight = false;
	if(result)
	{
		self->applyUpdateStatus(result->status, true);
		const bool isError = result->status.phase == u"error"_s
			|| (result->status.error.has_value() && !result->status.error->isEmpty());
		if(self->m_releasesGeneration == startReleasesGeneration)
		{
			if(result->catalog.has_value())
			{
				self->applyReleasesCatalog(*result->catalog);
			}
			else if(!isError)
			{
				self->m_releasesLoaded = false;
				if(self->m_dialog == u"update"_s)
				{
					self->loadReleases(true);
				}
			}
		}
		co_return;
	}
	if(force && !refgui::client::isConnectionLost(result.error()))
	{
		self->toast(refgui::workspace::ToastLevel::Error, result.error().message);
	}
	emit self->updateStatusChanged();
}

QString Workspace::effectiveCurrentVersion() const
{
	const QString statusVersion = m_updateStatus.currentVersion.trimmed();
	if(!statusVersion.isEmpty())
	{
		return statusVersion;
	}
	const QString serverVersion = backendVersion().trimmed();
	if(!serverVersion.isEmpty())
	{
		return serverVersion;
	}
	return QCoreApplication::applicationVersion().trimmed();
}

void Workspace::prepareUpdateDialog()
{
	clearReleaseDetail();
	if(m_releasesLoaded)
	{
		return;
	}
	m_releasesUseDefaultFilter = true;
	const bool shouldInclude = isPrereleaseVersion(effectiveCurrentVersion());
	if(m_releasesIncludePrerelease == shouldInclude)
	{
		return;
	}
	m_releasesIncludePrerelease = shouldInclude;
	emit releasesChanged();
}

void Workspace::loadReleases(bool force)
{
	if(m_readOnly || !m_connection.isConnected())
	{
		return;
	}
	const bool wantPre = m_releasesIncludePrerelease;
	if(!force && m_releasesLoaded && m_releasesError.isEmpty() && m_releasesLoadedIncludePrerelease == wantPre)
	{
		return;
	}
	if(!force && m_releasesLoading && m_releasesLoadingIncludePrerelease == wantPre)
	{
		return;
	}
	++m_releasesGeneration;
	m_releases.clear();
	m_releasesLoaded = false;
	m_releasesLoading = true;
	m_releasesLoadingIncludePrerelease = wantPre;
	m_releasesError.clear();
	clearReleaseDetail();
	emit releasesChanged();
	const std::optional<bool> includePrerelease = m_releasesUseDefaultFilter
		? std::nullopt
		: std::optional<bool>(m_releasesIncludePrerelease);
	runLoadReleases(includePrerelease, m_releasesGeneration);
}

void Workspace::setReleasesIncludePrerelease(bool enabled)
{
	m_releasesUseDefaultFilter = false;
	if(enabled == m_releasesIncludePrerelease)
	{
		return;
	}
	m_releasesIncludePrerelease = enabled;
	if(m_connection.isConnected())
	{
		loadReleases(true);
		return;
	}
	m_releasesLoaded = false;
	emit releasesChanged();
}

QCoro::Task<> Workspace::runLoadReleases(std::optional<bool> includePrerelease, int generation)
{
	const QPointer<Workspace> self(this);
	const Result<refgui::proto::ReleaseListPage> result =
		co_await m_connection.backend().client().listReleases(std::nullopt, std::nullopt, includePrerelease, true);
	if(!self || generation != self->m_releasesGeneration || !self->m_connection.isConnected())
	{
		co_return;
	}
	self->m_releasesLoading = false;
	if(!result)
	{
		self->m_releasesLoaded = false;
		self->m_releasesError = result.error().message;
		emit self->releasesChanged();
		co_return;
	}
	self->applyReleasesCatalog(*result);
}

void Workspace::applyReleasesCatalog(const refgui::proto::ReleaseListPage& page)
{
	++m_releasesGeneration;
	m_releases.clear();
	m_releases.reserve(page.releases.size());
	for(const refgui::proto::ReleaseSummary& release : page.releases)
	{
		m_releases.append(releaseSummaryToMap(release));
	}
	m_releasesLoaded = true;
	m_releasesLoadedIncludePrerelease = page.includePrerelease;
	m_releasesIncludePrerelease = page.includePrerelease;
	m_releasesUseDefaultFilter = false;
	m_releasesLoading = false;
	m_releasesError.clear();
	clearReleaseDetail();
	emit releasesChanged();
}

void Workspace::clearReleaseDetail()
{
	++m_releaseDetailGen;
	const bool changed = !m_releaseDetail.isEmpty()
		|| !m_releaseDetailTag.isEmpty()
		|| m_loadingReleaseDetail
		|| !m_releaseDetailError.isEmpty();
	m_releaseDetail.clear();
	m_releaseDetailTag.clear();
	m_loadingReleaseDetail = false;
	m_releaseDetailError.clear();
	if(changed)
	{
		emit releaseDetailChanged();
	}
}

void Workspace::loadReleaseNotes(const QString& tag)
{
	const QString trimmedTag = tag.trimmed();
	if(trimmedTag.isEmpty())
	{
		clearReleaseDetail();
		return;
	}
	++m_releaseDetailGen;
	m_releaseDetail.clear();
	m_releaseDetailTag = trimmedTag;
	m_releaseDetailError.clear();
	if(m_readOnly)
	{
		clearReleaseDetail();
		return;
	}
	if(!m_connection.isConnected())
	{
		m_loadingReleaseDetail = false;
		m_releaseDetailError = refgui::client::NotConnected;
		emit releaseDetailChanged();
		return;
	}
	m_loadingReleaseDetail = true;
	emit releaseDetailChanged();
	runLoadReleaseNotes(trimmedTag, m_releaseDetailGen);
}

QCoro::Task<> Workspace::runLoadReleaseNotes(QString tag, int generation)
{
	const QPointer<Workspace> self(this);
	const Result<refgui::proto::ReleaseSummary> result = co_await m_connection.backend().client().getReleaseNotes(tag);
	if(!self || generation != self->m_releaseDetailGen || !self->m_connection.isConnected())
	{
		co_return;
	}
	self->m_loadingReleaseDetail = false;
	if(!result)
	{
		self->m_releaseDetail.clear();
		self->m_releaseDetailError = result.error().message;
		emit self->releaseDetailChanged();
		co_return;
	}
	self->m_releaseDetail = releaseSummaryToMap(*result);
	self->m_releaseDetailTag = result->tag.isEmpty() ? tag : result->tag;
	self->m_releaseDetailError.clear();
	emit self->releaseDetailChanged();
}

void Workspace::applyUpdate(const QString& tag)
{
	if(m_readOnly || !m_connection.isConnected() || updateBusy())
	{
		return;
	}
	m_updateApplyInFlight = true;
	emit updateStatusChanged();
	const QString trimmedTag = tag.trimmed();
	const std::optional<bool> includePrerelease = trimmedTag.isEmpty() ? std::nullopt : std::optional<bool>(m_releasesIncludePrerelease);
	runApplyUpdate(trimmedTag, includePrerelease, m_updateGeneration);
}

QCoro::Task<> Workspace::runApplyUpdate(QString tag, std::optional<bool> includePrerelease, int generation)
{
	const QPointer<Workspace> self(this);
	const Result<refgui::proto::UpdateStatusInfo> result = co_await m_connection.backend().client().applyUpdate(std::move(tag), includePrerelease);
	if(!self || generation != self->m_updateGeneration)
	{
		co_return;
	}
	self->m_updateApplyInFlight = false;
	if(result)
	{
		self->applyUpdateStatus(*result, true);
		co_return;
	}
	if(!refgui::client::isConnectionLost(result.error()))
	{
		self->toast(refgui::workspace::ToastLevel::Error, result.error().message);
	}
	emit self->updateStatusChanged();
}

void Workspace::ackUpdated()
{
	if(m_readOnly || !m_connection.isConnected())
	{
		return;
	}
	runAckUpdated(m_updateGeneration);
}

QCoro::Task<> Workspace::runAckUpdated(int generation)
{
	const QPointer<Workspace> self(this);
	const Result<refgui::proto::UpdateStatusInfo> result = co_await m_connection.backend().client().ackUpdated();
	if(!self || generation != self->m_updateGeneration || !result)
	{
		co_return;
	}
	self->applyUpdateStatus(*result);
}

void Workspace::applyUpdateStatus(const refgui::proto::UpdateStatusInfo& status, bool forceEmit)
{
	const bool changed = (m_updateStatus != status);
	m_updateStatus = status;
	if(changed || forceEmit)
	{
		emit updateStatusChanged();
	}
	maybeAutoOpenPostUpdateReleaseNotes();
}

void Workspace::maybeAutoOpenPostUpdateReleaseNotes()
{
	if(m_options.smoke || m_postUpdateHandled || m_postUpdateClaimInFlight || !m_connection.isConnected())
	{
		return;
	}
	const QString fromVersion = m_updateStatus.justUpdatedFrom.value_or(QString()).trimmed();
	if(fromVersion.isEmpty())
	{
		return;
	}
	const QString toVersion = m_updateStatus.currentVersion.trimmed();
	if(!tryClaimPostUpdateNotesFile(fromVersion, toVersion))
	{
		m_postUpdateHandled = true;
		return;
	}
	m_postUpdateHandled = true;
	m_postUpdateClaimInFlight = true;
	claimAndOpenPostUpdateReleaseNotes(fromVersion, toVersion, m_updateGeneration);
}

QCoro::Task<> Workspace::claimAndOpenPostUpdateReleaseNotes(QString fromVersion, QString toVersion, int generation)
{
	const QPointer<Workspace> self(this);
	const Result<refgui::proto::UpdateStatusInfo> result = co_await m_connection.backend().client().ackUpdated();
	if(!self || generation != self->m_updateGeneration)
	{
		co_return;
	}
	self->m_postUpdateClaimInFlight = false;
	if(result)
	{
		self->applyUpdateStatus(*result);
	}
	if(!self->m_connection.isConnected())
	{
		co_return;
	}
	if(self->m_dialog.isEmpty())
	{
		self->openDialog(u"update"_s,
		                 {{u"autoOpened"_s, true},
		                  {u"highlightCurrent"_s, true},
		                  {u"fromVersion"_s, fromVersion},
		                  {u"toVersion"_s, toVersion}});
	}
}

void Workspace::onUpdateApplying(const refgui::proto::UpdateApplyingFrame& applying)
{
	if(m_updateApplying)
	{
		return;
	}
	m_updateApplying = true;
	emit updateApplyingChanged();
	saveUpdateViewSnapshot();
	emit updateApplyingQuitRequested(applying.fromVersion, applying.toVersion, applying.relaunch);
	if(m_quitOnUpdateApplying)
	{
		QPointer<Workspace> self(this);
		QMetaObject::invokeMethod(
			this,
			[self] {
				if(self)
				{
					self->m_connection.shutdown();
				}
				if(QCoreApplication::instance() != nullptr)
				{
					QCoreApplication::exit(0);
				}
			},
			Qt::QueuedConnection);
	}
}

void Workspace::saveUpdateViewSnapshot() const
{
	const QString dirPath = refgui::client::stateDirectory();
	QDir dir(dirPath);
	if(!dir.exists() && !dir.mkpath(u"."_s))
	{
		qCWarning(lcWorkspaceUpdate) << "cannot create state directory for update view snapshot:" << dirPath;
		return;
	}

	QJsonObject payload;
	payload.insert(u"currentSessionId"_s, currentId());
	payload.insert(u"focusedTileId"_s, m_focusedTile);
	payload.insert(u"splitView"_s, m_split);
	payload.insert(u"zoomedId"_s, m_zoomed);
	payload.insert(u"floatingMode"_s, m_floatingMode);
	payload.insert(u"timestamp"_s, QDateTime::currentMSecsSinceEpoch());

	const QString filePath = dir.filePath(u"gui-update-view-%1.json"_s.arg(QCoreApplication::applicationPid()));
	QSaveFile out(filePath);
	if(!out.open(QIODevice::WriteOnly | QIODevice::Truncate))
	{
		qCWarning(lcWorkspaceUpdate) << "cannot open update view snapshot for writing:" << filePath << out.errorString();
		return;
	}
	out.write(QJsonDocument(payload).toJson(QJsonDocument::Compact));
	if(!out.commit())
	{
		qCWarning(lcWorkspaceUpdate) << "cannot commit update view snapshot:" << filePath << out.errorString();
	}
}

void Workspace::claimUpdateViewSnapshot()
{
	const QString dirPath = refgui::client::stateDirectory();
	const QDir dir(dirPath);
	if(!dir.exists())
	{
		return;
	}

	const qint64 nowMs = QDateTime::currentMSecsSinceEpoch();
	// Clean up stale claimed files left behind by a crashed process.
	const QFileInfoList staleClaims = dir.entryInfoList({u"gui-update-view-*.claimed-*"_s}, QDir::Files);
	for(const QFileInfo& stale : staleClaims)
	{
		if(nowMs - stale.lastModified().toMSecsSinceEpoch() > ViewSnapshotTtlMs)
		{
			QFile::remove(stale.absoluteFilePath());
		}
	}

	QFileInfoList candidates = dir.entryInfoList({u"gui-update-view-*.json"_s}, QDir::Files);
	std::ranges::sort(candidates, [](const QFileInfo& a, const QFileInfo& b) {
		return a.fileName() < b.fileName();
	});

	const QString claimSuffix = u".claimed-%1"_s.arg(QCoreApplication::applicationPid());
	for(const QFileInfo& candidate : candidates)
	{
		const QString sourcePath = candidate.absoluteFilePath();
		const QString claimedPath = sourcePath + claimSuffix;
		if(!QFile::rename(sourcePath, claimedPath))
		{
			continue; // claimed by another relaunched window
		}

		QByteArray raw;
		{
			QFile file(claimedPath);
			if(file.open(QIODevice::ReadOnly))
			{
				raw = file.readAll();
			}
		}
		QFile::remove(claimedPath);

		const QJsonDocument doc = QJsonDocument::fromJson(raw);
		if(!doc.isObject())
		{
			continue;
		}
		const QJsonObject obj = doc.object();
		const qint64 ts = obj.value(u"timestamp"_s).toInteger(0);
		if(ts <= 0 || (nowMs - ts) > ViewSnapshotTtlMs || (ts - nowMs) > MaxFutureSkewMs)
		{
			continue; // expired snapshot
		}

		UpdateViewSnapshot snap;
		snap.currentSessionId = obj.value(u"currentSessionId"_s).toString().trimmed();
		snap.focusedTileId = obj.value(u"focusedTileId"_s).toString().trimmed();
		snap.splitView = obj.value(u"splitView"_s).toBool(false);
		snap.zoomedId = obj.value(u"zoomedId"_s).toString().trimmed();
		snap.floatingMode = obj.value(u"floatingMode"_s).toBool(false);
		m_pendingUpdateViewRestore = std::move(snap);
		return;
	}
}
