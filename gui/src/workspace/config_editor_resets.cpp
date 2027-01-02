#include "workspace/config_editor_controller.h"

#include <QPointer>
#include <QSet>
#include <QSignalBlocker>
#include <QUuid>
#include <algorithm>
#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::workspace
{
namespace
{
constexpr qsizetype MaxResetSteps = 12;

bool isRuleBlock(const QStringList& path)
{
	if(path.size() != 1 && !(path.size() == 3 && (path.first() == "agent"_L1 || path.first() == "mode"_L1)))
	{
		return false;
	}
	return path.last() == "permission"_L1 || path.last() == "delay"_L1 || path.last() == "tools"_L1;
}

// These are hints for selecting changes, not a client-side patch to be applied or saved.
// The server validates every target against the actual subscription and the complete draft.
void collectChanges(const OrderedJsonValue& before, const OrderedJsonValue& after, QStringList& path,
                    QList<proto::ConfigChange>& changes)
{
	if(before == after)
	{
		return;
	}
	if(!isRuleBlock(path) && (before.isObject() || before.isUndefined()) && after.isObject()
	   && (before.isObject() || !after.toObject().isEmpty()))
	{
		const auto oldObject = before.toObject();
		const auto newObject = after.toObject();
		for(const auto& entry : oldObject.entries())
		{
			path.append(entry.key);
			collectChanges(entry.value, newObject.value(entry.key), path, changes);
			path.removeLast();
		}
		for(const auto& entry : newObject.entries())
		{
			if(!oldObject.contains(entry.key))
			{
				path.append(entry.key);
				collectChanges({}, entry.value, path, changes);
				path.removeLast();
			}
		}
		return;
	}
	const auto kind = after.isUndefined() ? u"removed"_s : before.isUndefined() ? u"added"_s : u"set"_s;
	changes.append(proto::ConfigChange{.path = path, .kind = kind});
}

bool isPrefix(const QStringList& path, const QStringList& other)
{
	return !path.isEmpty() && path.size() <= other.size() && std::equal(path.cbegin(), path.cend(), other.cbegin());
}

struct Alias
{
	qsizetype index;
	QStringList names;
};

std::optional<Alias> aliasAt(const QStringList& path)
{
	if(path.size() < 3)
	{
		return std::nullopt;
	}
	static const Alias base{3, {u"baseURL"_s, u"baseUrl"_s, u"base_url"_s}};
	static const Alias api{3, {u"apiKey"_s, u"api_key"_s}};
	static const Alias reasoning{4, {u"reasoning"_s, u"thinking"_s}};
	static const Alias disable{2, {u"disable"_s, u"disabled"_s}};
	static const Alias spawn{2, {u"can_spawn"_s, u"spawn"_s}};
	static const Alias env{2, {u"environment"_s, u"env"_s}};
	const auto match = [&](const Alias& alias) -> std::optional<Alias> {
		if(path.size() > alias.index && alias.names.contains(path.at(alias.index)))
		{
			return alias;
		}
		return std::nullopt;
	};
	if(path.first() == "provider"_L1 && path.at(2) == "options"_L1)
	{
		return match(base).or_else([&] { return match(api); });
	}
	if(path.first() == "provider"_L1 && path.at(2) == "models"_L1)
	{
		return match(reasoning);
	}
	if(path.first() == "agent"_L1 || path.first() == "mode"_L1)
	{
		return match(disable).or_else([&] { return match(spawn); });
	}
	return path.first() == "mcp"_L1 ? match(env) : std::nullopt;
}

QStringList groupPath(QStringList path)
{
	if(const auto alias = aliasAt(path))
	{
		path[alias->index] = alias->names.first();
	}
	return path;
}

bool hits(const QSet<QStringList>& groups, const QStringList& path)
{
	auto prefix = groupPath(path);
	while(!prefix.isEmpty())
	{
		if(groups.contains(prefix))
		{
			return true;
		}
		prefix.removeLast();
	}
	return false;
}

bool currentTarget(const proto::ResetTarget& target, const QList<proto::ConfigChange>& changes,
                   const proto::SubscriptionEdits& saved, const QStringList& released)
{
	if(target.all)
	{
		return true;
	}
	const QSet<QString> ids(target.ids.cbegin(), target.ids.cend());
	const QSet<QStringList> paths(target.draftPaths.cbegin(), target.draftPaths.cend());
	if((ids.isEmpty() && paths.isEmpty()) || ids.size() != target.ids.size() || paths.size() != target.draftPaths.size())
	{
		return false;
	}
	QSet<QString> currentIds;
	QSet<QStringList> currentDraft;
	for(const auto& item : changes)
	{
		if(item.id && !released.contains(*item.id))
		{
			currentIds.insert(*item.id);
		}
		else if(!item.id && !item.path.isEmpty())
		{
			currentDraft.insert(item.path);
		}
	}
	if(!currentIds.contains(ids) || !currentDraft.contains(paths))
	{
		return false;
	}
	// Replacing a parent does not grant permission to release its visible children.
	QSet<QStringList> groups;
	for(const auto& path : paths)
	{
		groups.insert(groupPath(path));
	}
	const auto coveredChild = [&](const proto::ConfigChange& pin) {
		return pin.id && !released.contains(*pin.id) && !ids.contains(*pin.id) && pin.path.size() > 1
			&& hits(groups, pin.path.mid(0, pin.path.size() - 1));
	};
	return std::none_of(saved.changes.cbegin(), saved.changes.cend(), coveredChild)
		&& std::none_of(changes.cbegin(), changes.cend(), coveredChild);
}

using SavedPaths = QMap<QString, QStringList>;

bool validPreviewChanges(const QList<proto::ConfigChange>& changes, const SavedPaths& saved,
                         const QSet<QString>& released)
{
	QSet<QStringList> visible;
	QSet<QString> seenIds;
	for(const auto& item : changes)
	{
		if(item.blocked || (!item.path.isEmpty() && visible.contains(item.path)))
		{
			return false;
		}
		if(!item.path.isEmpty())
		{
			visible.insert(item.path);
		}
		if(!item.id)
		{
			continue;
		}
		if(item.id->isEmpty() || released.contains(*item.id) || seenIds.contains(*item.id))
		{
			return false;
		}
		seenIds.insert(*item.id);
		const auto old = saved.constFind(*item.id);
		if(old == saved.cend() || (!old->isEmpty() && !item.path.isEmpty() && *old != item.path))
		{
			return false;
		}
	}
	return true;
}

void recoverPin(proto::ConfigChange& item, const QMap<QStringList, proto::ConfigChange>& retained)
{
	QStringList path;
	for(const auto& key : std::as_const(item.path))
	{
		path.append(key);
		const auto saved = retained.constFind(path);
		if(saved == retained.cend())
		{
			continue;
		}
		if(path != item.path)
		{
			// Only a Put keeps an entire subtree atomic after a neutral preview.
			if(saved->kind == "removed"_L1)
			{
				return;
			}
			item.path = path;
			item.kind = u"set"_s;
		}
		item.id = saved->id;
		item.blocked = saved->blocked;
		return;
	}
}

QVariantMap targetFor(const QList<proto::ConfigChange>& changes, bool modified)
{
	QStringList ids;
	QVariantList paths;
	for(const auto& item : changes)
	{
		if(item.id)
		{
			ids.append(*item.id);
		}
		else
		{
			paths.append(QVariant(item.path));
		}
	}
	return {{u"modified"_s, modified}, {u"available"_s, !changes.isEmpty()}, {u"ids"_s, ids}, {u"draftPaths"_s, paths}};
}

bool hasResetBaseline(const std::optional<proto::SubscriptionEdits>& edits)
{
	return edits && (edits->status == "ready"_L1 || edits->status == "conflict"_L1);
}

} // namespace

bool ConfigEditorController::writable() const
{
	return m_connection.isConnected() && !m_connection.isReadOnly() && m_connection.protocol() == proto::ProtocolVersion;
}

bool ConfigEditorController::canEdit() const
{
	return m_loaded && writable() && (!m_selectedFileSubscribed
	       || (m_edits && (m_edits->status == "ready"_L1
	                       || m_edits->status == "conflict"_L1
	                       || m_edits->status == "drift"_L1
	                       || m_edits->status == "baseline_missing"_L1)));
}

QString ConfigEditorController::editStatus() const
{
	if(!m_selectedFileSubscribed)
	{
		return {};
	}
	if(m_edits && m_edits->status == "conflict"_L1 && !m_releaseIds.isEmpty())
	{
		// Only the draft has resolved the conflict; discarding restores the server status.
		return u"ready"_s;
	}
	return m_edits ? m_edits->status : u"baseline_missing"_s;
}

std::optional<QString> ConfigEditorController::expectedRevision() const
{
	return m_edits ? std::optional<QString>(m_edits->revision) : std::nullopt;
}

QString ConfigEditorController::editError(const QString& code) const
{
	if(code == "config_conflict"_L1)
	{
		return tr("Reset the conflicting changes together or reset all. Your draft has not been replaced.");
	}
	if(code == "config_trust_required"_L1)
	{
		return tr("The destination changed. Review the source and create a separate subscription.");
	}
	if(code == "invalid_reset"_L1)
	{
		return tr("This change cannot be reset separately. Check the draft or reset the entire block.");
	}
	if(code == "config_commit_unknown"_L1)
	{
		return tr("Save outcome unknown. Keep a copy and reload before retrying.");
	}
	return tr("Configuration is stale or unavailable. Keep a copy of your draft and reload.");
}

bool ConfigEditorController::restoreSavedEdits()
{
	m_changesTimer.stop();
	m_releaseIds.clear();
	m_anchor.reset();
	if(hasResetBaseline(m_edits))
	{
		if(const auto root = ConfigJsonPatcher::comparisonRoot(m_baselineRawText))
		{
			m_anchor = *root;
		}
	}
	m_origins.clear();
	m_anchorChanges = m_edits ? m_edits->changes : QList<proto::ConfigChange>{};
	m_changes = m_anchorChanges;
	m_changesDirty = false;
	m_draftEditsPending = false;
	m_selectionStart = m_selectionEnd = 0;
	m_draftFormattedDisplay = true;
	return clearDraftSteps();
}

void ConfigEditorController::clearResetHistory()
{
	const bool revoked = clearDraftSteps();
	const QPointer<ConfigEditorController> self(this);
	if(revoked)
	{
		emit busyStateChanged();
	}
	if(self)
	{
		emit draftEditsChanged();
	}
}

bool ConfigEditorController::clearDraftSteps()
{
	++m_draftSerial;
	const bool revoked = m_resetReview.has_value();
	m_resetReview.reset();
	m_undo.clear();
	m_redo.clear();
	return revoked;
}

void ConfigEditorController::syncChanges() const
{
	if(!m_changesDirty)
	{
		return;
	}
	m_changesDirty = false;
	m_changes = m_anchorChanges;
	if(!hasResetBaseline(m_edits) || !m_anchor || !m_parseError.isEmpty())
	{
		return;
	}
	const auto root = ConfigJsonPatcher::comparisonRoot(m_rawText);
	if(!root)
	{
		return;
	}
	const ConfigJsonPatcher current(*root);
	QMap<QStringList, proto::ConfigChange> retained;
	for(const auto& saved : std::as_const(m_edits->changes))
	{
		if(saved.id && !saved.path.isEmpty() && !m_releaseIds.contains(*saved.id))
		{
			retained.insert(saved.path, saved);
		}
	}
	QMap<QStringList, qsizetype> indexByPath;
	for(qsizetype i = 0; i < m_changes.size(); ++i)
	{
		if(!m_changes.at(i).path.isEmpty())
		{
			indexByPath.insert(m_changes.at(i).path, i);
		}
	}
	QList<proto::ConfigChange> delta;
	QStringList walkPath;
	collectChanges(OrderedJsonValue(*m_anchor), OrderedJsonValue(*root), walkPath, delta);
	QList<qsizetype> removedIndices;
	for(const auto& change : std::as_const(delta))
	{
		// Find the shortest existing prefix in m_changes in O(depth).
		qsizetype foundIdx = -1;
		QStringList prefix;
		prefix.reserve(change.path.size());
		for(const auto& key : change.path)
		{
			prefix.append(key);
			const auto it = indexByPath.constFind(prefix);
			if(it != indexByPath.cend())
			{
				foundIdx = it.value();
				break;
			}
		}
		if(foundIdx < 0)
		{
			indexByPath.insert(change.path, m_changes.size());
			m_changes.append(change);
		}
		else if(m_changes.at(foundIdx).path == change.path)
		{
			auto& existing = m_changes[foundIdx];
			if(!existing.id && existing.kind == "added"_L1 && change.kind == "removed"_L1)
			{
				indexByPath.remove(existing.path);
				removedIndices.append(foundIdx);
			}
			else if(change.kind == "removed"_L1 || existing.kind == "removed"_L1)
			{
				existing.kind = change.kind;
			}
		}
	}
	if(!removedIndices.isEmpty())
	{
		std::sort(removedIndices.begin(), removedIndices.end(), std::greater<>());
		for(const qsizetype idx : removedIndices)
		{
			m_changes.removeAt(idx);
		}
	}
	for(auto& item : m_changes)
	{
		if(!item.id)
		{
			recoverPin(item, retained);
		}
	}
	QSet<QString> seen;
	m_changes.removeIf([&](const auto& item) {
		if(item.id)
		{
			const bool duplicate = seen.contains(*item.id);
			seen.insert(*item.id);
			return duplicate;
		}
		const auto origin = m_origins.constFind(item.path);
		return origin != m_origins.cend() && origin.value() == current.orderedValueAt(item.path);
	});
}

void ConfigEditorController::updateChanges(bool branch, bool defer)
{
	++m_draftSerial;
	clearReview();
	if(branch)
	{
		m_redo.clear();
	}
	if(!hasResetBaseline(m_edits) || !m_anchor || !m_parseError.isEmpty())
	{
		m_changesTimer.stop();
		m_changes = m_anchorChanges;
		m_changesDirty = false;
		m_draftEditsPending = false;
		emit draftEditsChanged();
		return;
	}
	m_changesDirty = true;
	m_draftEditsPending = true;
	if(defer)
	{
		m_changesTimer.start();
		return;
	}
	m_changesTimer.stop();
	syncChanges();
	m_draftEditsPending = false;
	emit draftEditsChanged();
}

QVariantMap ConfigEditorController::resetGroup(const QStringList& path) const
{
	syncChanges();
	QList<proto::ConfigChange> matches;
	for(const auto& item : m_changes)
	{
		if(isPrefix(path, item.path))
		{
			matches.append(item);
		}
	}
	return targetFor(matches, !matches.isEmpty());
}

QVariantMap ConfigEditorController::resetTarget(const QVariantList& paths) const
{
	syncChanges();
	bool modified = false;
	QList<proto::ConfigChange> matches;
	for(const auto& item : m_changes)
	{
		for(const auto& candidate : paths)
		{
			const auto path = candidate.toStringList();
			if(isPrefix(path, item.path))
			{
				modified = true;
				if(item.path == path)
				{
					matches.append(item);
					break;
				}
			}
		}
	}
	return targetFor(matches, modified);
}

QVariantList ConfigEditorController::subscriptionChanges() const
{
	syncChanges();
	QVariantList rows;
	QList<proto::ConfigChange> blocked;
	for(const auto& item : m_changes)
	{
		if(item.blocked)
		{
			blocked.append(item);
		}
	}
	const auto conflicts = targetFor(blocked, true);
	for(const auto& item : m_changes)
	{
		// No values or removed dynamic keys in labels, logs or errors.
		rows.append(QVariantMap{{u"path"_s, item.path}, {u"kind"_s, item.kind}, {u"blocked"_s, item.blocked},
		                        {u"target"_s, item.blocked ? conflicts : targetFor({item}, true)}});
	}
	return rows;
}

void ConfigEditorController::setDraftSelection(int start, int end, bool formattedDisplay)
{
	m_selectionStart = start;
	m_selectionEnd = end;
	m_draftFormattedDisplay = formattedDisplay;
}

ConfigEditorController::DraftState ConfigEditorController::draft() const
{
	return {m_rawText, m_releaseIds, m_anchor, m_anchorChanges, m_origins, m_mode,
	        m_selectionStart, m_selectionEnd, m_draftFormattedDisplay};
}

void ConfigEditorController::resetOverrides(const QVariantMap& target, bool all)
{
	if(isBusy() || !canEdit() || !hasResetBaseline(m_edits) || !m_anchor || !m_parseError.isEmpty())
	{
		return;
	}
	m_changesTimer.stop();
	syncChanges();
	proto::ResetTarget selection{.all = all};
	if(!all)
	{
		selection.ids = target.value(u"ids"_s).toStringList();
		const auto paths = target.value(u"draftPaths"_s).toList();
		for(const auto& path : paths)
		{
			selection.draftPaths.append(path.toStringList());
		}
		if(!currentTarget(selection, m_changes, *m_edits, m_releaseIds))
		{
			const QPointer<ConfigEditorController> self(this);
			const int epoch = m_mutationEpoch, serial = m_fetchSerial;
			const auto version = m_draftSerial;
			setErrorText(editError(u"invalid_reset"_s));
			if(self && epoch == m_mutationEpoch && serial == m_fetchSerial && version == m_draftSerial
			   && std::exchange(m_draftEditsPending, false))
			{
				emit draftEditsChanged();
			}
			return;
		}
	}
	const QPointer<ConfigEditorController> self(this);
	const int epoch = m_mutationEpoch, serial = m_fetchSerial;
	const auto version = m_draftSerial;
	setErrorText({});
	if(!self || epoch != m_mutationEpoch || serial != m_fetchSerial || version != m_draftSerial)
	{
		return;
	}
	previewResetTask(m_selectedFile, m_edits->revision, draft(), std::move(selection));
}

bool ConfigEditorController::currentReview(const ResetReview& review) const
{
	syncChanges();
	if(review.epoch != m_mutationEpoch || review.serial != m_fetchSerial || review.version != m_draftSerial
	   || !canEdit() || !hasResetBaseline(m_edits) || review.file != m_selectedFile || review.expected != m_edits->revision
	   || review.before.rawText != m_rawText || review.before.releaseIds != m_releaseIds || review.before.mode != m_mode
	   || review.saved.status != m_edits->status || !m_parseError.isEmpty())
	{
		return false;
	}
	const auto same = [](const auto& a, const auto& b) {
		return a.id == b.id && a.path == b.path && a.kind == b.kind && a.blocked == b.blocked;
	};
	return std::equal(review.saved.changes.cbegin(), review.saved.changes.cend(),
	                  m_edits->changes.cbegin(), m_edits->changes.cend(), same)
		&& std::equal(review.marks.cbegin(), review.marks.cend(), m_changes.cbegin(), m_changes.cend(), same)
		&& currentTarget(review.target, m_changes, *m_edits, m_releaseIds);
}

std::optional<ConfigEditorController::ResetCheck> ConfigEditorController::extraReleases(const ResetReview& review) const
{
	const auto& preview = review.preview;
	const auto result = ConfigJsonPatcher::comparisonRoot(preview.rawText);
	if(!m_hasValidBaseline || preview.file != review.file || preview.revision != review.expected
	   || !result || !ConfigJsonPatcher::parseJsonc(preview.rawText))
	{
		return std::nullopt;
	}
	const QSet<QString> previous(review.before.releaseIds.cbegin(), review.before.releaseIds.cend());
	const QSet<QString> released(preview.releaseIds.cbegin(), preview.releaseIds.cend());
	if(released.size() != preview.releaseIds.size())
	{
		return std::nullopt;
	}
	SavedPaths saved;
	QSet<QString> hidden;
	for(const auto& pin : review.saved.changes)
	{
		if(!pin.id || pin.id->isEmpty())
		{
			return std::nullopt;
		}
		if(pin.blocked && !released.contains(*pin.id))
		{
			return std::nullopt;
		}
		saved.insert(*pin.id, pin.path);
		if(pin.path.isEmpty())
		{
			hidden.insert(*pin.id);
		}
	}
	if(!released.contains(previous)
	   || (review.saved.status == "conflict"_L1 && !saved.isEmpty() && released.isEmpty())
	   || std::any_of(released.cbegin(), released.cend(), [&](const auto& id) { return !saved.contains(id); }))
	{
		return std::nullopt;
	}
	if(!validPreviewChanges(preview.changes, saved, released))
	{
		return std::nullopt;
	}

	const auto& target = review.target;
	if(target.all)
	{
		if(released.size() != saved.size() || !preview.changes.isEmpty())
		{
			return std::nullopt;
		}
		return ResetCheck{};
	}

	const QSet<QString> selected(target.ids.cbegin(), target.ids.cend());
	QSet<QStringList> expectedGroups;
	for(const auto& path : target.draftPaths)
	{
		expectedGroups.insert(groupPath(path));
	}
	for(const auto& id : selected)
	{
		if(!released.contains(id) || previous.contains(id))
		{
			return std::nullopt;
		}
		const auto path = saved.value(id);
		if(!path.isEmpty())
		{
			expectedGroups.insert(groupPath(path));
		}
	}

	// Count hidden/unnamed entries from the markers visible at dispatch time.
	for(const auto& item : review.marks)
	{
		if(item.id)
		{
			if(item.path.isEmpty())
			{
				hidden.insert(*item.id);
			}
			else
			{
				hidden.remove(*item.id);
			}
		}
	}

	ResetCheck check;
	for(const auto& id : preview.releaseIds)
	{
		if(previous.contains(id) || selected.contains(id) || hits(expectedGroups, saved.value(id)))
		{
			continue;
		}
		check.extra.append(id);
		check.hidden += hidden.contains(id);
	}
	return check;
}

QCoro::Task<> ConfigEditorController::previewResetTask(QString file, QString expected, DraftState before, proto::ResetTarget target)
{
	ResetReview review{{}, file, expected, ++m_fetchSerial, m_mutationEpoch, m_draftSerial,
	                   std::move(before), std::move(target), *m_edits, m_changes, {}, {}};
	const QPointer<ConfigEditorController> self(this);
	const auto current = [this, self, epoch = review.epoch, serial = review.serial] {
		return self && epoch == m_mutationEpoch && serial == m_fetchSerial;
	};
	setLoading(true);
	if(!current())
	{
		co_return;
	}
	if(!currentReview(review))
	{
		setLoading(false);
		if(current() && review.version == m_draftSerial && std::exchange(m_draftEditsPending, false))
		{
			emit draftEditsChanged();
		}
		co_return;
	}
	auto result = co_await m_connection.backend().client().previewConfigReset(
		file, expected, review.before.rawText, review.before.releaseIds, review.target);
	if(!current())
	{
		co_return;
	}
	std::optional<ResetCheck> check;
	if(result && currentReview(review))
	{
		review.preview = std::move(*result);
		check = extraReleases(review);
	}
	if(!check)
	{
		const auto code = result || result.error().code == "config_commit_unknown"_L1 ? QString() : result.error().code;
		setErrorText(editError(code));
	}
	else
	{
		review.check = std::move(*check);
		if(!review.check.extra.isEmpty())
		{
			review.ticket = QUuid::createUuid().toString(QUuid::WithoutBraces);
			m_resetReview = std::move(review);
		}
		else
		{
			adoptReset(std::move(review));
		}
	}
	if(current())
	{
		setLoading(false);
		if(current() && review.version == m_draftSerial && std::exchange(m_draftEditsPending, false))
		{
			emit draftEditsChanged();
		}
	}
}

QVariantMap ConfigEditorController::resetReview() const
{
	if(!m_resetReview)
	{
		return {};
	}
	const auto& review = *m_resetReview;
	return {{u"ticket"_s, review.ticket}, {u"count"_s, int(review.check.extra.size())}, {u"hiddenCount"_s, review.check.hidden}};
}

void ConfigEditorController::clearReview()
{
	if(m_resetReview)
	{
		m_resetReview.reset();
		emit busyStateChanged();
	}
}

void ConfigEditorController::resolveResetReview(const QString& ticket, bool accept)
{
	if(!m_resetReview || ticket != m_resetReview->ticket)
	{
		return;
	}
	if(!accept)
	{
		clearReview();
		return;
	}
	const QPointer<ConfigEditorController> self(this);
	if(!currentReview(*m_resetReview) || extraReleases(*m_resetReview) != m_resetReview->check)
	{
		m_resetReview.reset();
		setErrorText(editError({}));
		if(self)
		{
			emit busyStateChanged();
		}
		return;
	}
	// Consume before notifying; keep operations locked while installing the new anchor and history.
	auto review = std::move(*m_resetReview);
	m_resetReview.reset();
	m_loading = true;
	const int epoch = review.epoch, serial = review.serial;
	adoptReset(std::move(review));
	if(self && epoch == m_mutationEpoch && serial == m_fetchSerial)
	{
		setLoading(false);
	}
}

void ConfigEditorController::adoptReset(ResetReview review)
{
	const auto& preview = review.preview;
	const auto parsed = ConfigJsonPatcher::parseJsonc(preview.rawText);
	const auto anchor = ConfigJsonPatcher::comparisonRoot(preview.rawText);
	if(!parsed || !anchor)
	{
		setErrorText(editError({}));
		return;
	}
	const auto mode = m_mode == "visual"_L1 && !visualRoundTripSafe(preview.rawText) ? u"json"_s : m_mode;
	DraftOrigins origins;
	// First conflict preview changes the upstream basis. Never infer C from E.
	if(m_anchor && editStatus() != "conflict"_L1)
	{
		const ConfigJsonPatcher previous(*m_anchor);
		for(const auto& change : preview.changes)
		{
			if(change.id || change.path.isEmpty())
			{
				continue;
			}
			if(m_origins.contains(change.path))
			{
				origins.insert(change.path, m_origins.value(change.path));
			}
			else if(std::none_of(m_anchorChanges.cbegin(), m_anchorChanges.cend(), [&](const auto& mark) {
				return isPrefix(mark.path, change.path) || isPrefix(change.path, mark.path);
			}))
			{
				origins.insert(change.path, previous.orderedValueAt(change.path));
			}
		}
	}
	const DraftState after{preview.rawText, preview.releaseIds, *anchor, preview.changes, std::move(origins), mode, 0, 0, true};
	m_redo.clear();
	m_undo.append(ResetStep{std::move(review.before), after});
	if(m_undo.size() > MaxResetSteps)
	{
		m_undo.removeFirst();
	}
	restoreDraft(after, parsed->orderedRoot());
}

void ConfigEditorController::restoreDraft(const DraftState& state, const OrderedJsonObject& root)
{
	const bool changedMode = m_mode != state.mode;
	const auto oldParseError = m_parseError;
	const auto oldError = m_errorText;
	const bool wasDirty = m_dirty;
	{
		// No observer may see a new anchor paired with old markers, history or dirty state.
		const QSignalBlocker blocker(this);
		m_mode = state.mode;
		m_rawText = state.rawText;
		m_releaseIds = state.releaseIds;
		m_anchor = state.anchor;
		m_origins = state.origins;
		m_anchorChanges = state.changes;
		setDraftSelection(state.start, state.end, state.formattedDisplay);
		m_patcher.setOrderedRoot(root);
		setParseError({});
		setErrorText({});
		++m_revision;
		updateDirty(m_rawText != m_baselineRawText);
		updateChanges(false);
	}

	// Direct connections may synchronously discard, reset, edit again or destroy us.
	const QPointer<ConfigEditorController> self(this);
	const auto current = [this, self, epoch = m_mutationEpoch, serial = m_fetchSerial, version = m_draftSerial] {
		return self && epoch == m_mutationEpoch && serial == m_fetchSerial && version == m_draftSerial;
	};
	if(oldParseError != m_parseError)
	{
		emit parseErrorChanged();
	}
	if(current() && oldError != m_errorText)
	{
		emit errorTextChanged();
	}
	if(current() && wasDirty != m_dirty)
	{
		emit dirtyChanged();
	}
	if(current())
	{
		emit draftEditsChanged();
	}
	if(current() && changedMode)
	{
		emit modeChanged();
	}
	if(current())
	{
		emit parsedChanged();
	}
	if(current())
	{
		emit rawTextChanged();
	}
	if(!current())
	{
		return;
	}
	emit draftReplaced(state.start, state.end);
}

void ConfigEditorController::undoReset(bool redo)
{
	auto& from = redo ? m_redo : m_undo;
	auto& to = redo ? m_undo : m_redo;
	if(isBusy() || !canEdit() || !hasResetBaseline(m_edits) || from.isEmpty() || !m_parseError.isEmpty())
	{
		return;
	}
	// Coalesce ordinary edits between two reset boundaries. Undo them separately
	// before crossing the reset; keep the exact edited state for redo, even if
	// the native text undo stack is cleared when replacing the document.
	const bool ordinary = !redo && (m_rawText != from.last().after.rawText || m_releaseIds != from.last().after.releaseIds);
	auto step = ordinary ? ResetStep{from.last().after, draft()} : from.last();
	const auto destination = redo ? step.after : step.before;
	const auto checked = ConfigJsonPatcher::parseJsonc(destination.rawText);
	if(!checked || !ConfigJsonPatcher::comparisonRoot(destination.rawText))
	{
		return;
	}
	if(!ordinary)
	{
		from.removeLast();
	}
	to.append(std::move(step));
	if(to.size() > MaxResetSteps)
	{
		to.removeFirst();
	}
	restoreDraft(destination, checked->orderedRoot());
}

} // namespace refgui::workspace
