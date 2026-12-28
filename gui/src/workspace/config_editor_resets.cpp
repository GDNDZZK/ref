#include "workspace/config_editor_controller.h"

#include <QPointer>
#include <QSet>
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
void collectChanges(const OrderedJsonValue& before, const OrderedJsonValue& after, const QStringList& path,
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
			collectChanges(entry.value, newObject.value(entry.key), path + QStringList{entry.key}, changes);
		}
		for(const auto& entry : newObject.entries())
		{
			if(!oldObject.contains(entry.key))
			{
				collectChanges({}, entry.value, path + QStringList{entry.key}, changes);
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

bool hasAlias(const QStringList& path)
{
	return aliasAt(path).has_value();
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
	for(const auto& pin : saved.changes)
	{
		if(released.contains(*pin.id) || ids.contains(*pin.id))
		{
			continue;
		}
		auto parent = groupPath(pin.path);
		while(parent.size() > 1)
		{
			parent.removeLast();
			if(groups.contains(parent))
			{
				return false;
			}
		}
	}
	return true;
}

using SavedPaths = QMap<QString, QStringList>;

bool validPreviewChanges(const QList<proto::ConfigChange>& changes, const SavedPaths& saved)
{
	// The protocol reader already rejects duplicate or released IDs and unnamed non-deletions.
	QSet<QStringList> visible;
	for(const auto& item : changes)
	{
		if(item.blocked || (!item.path.isEmpty() && visible.contains(item.path)))
		{
			return false;
		}
		visible.insert(item.path);
		if(!item.id)
		{
			continue;
		}
		const auto old = saved.constFind(*item.id);
		if(old == saved.cend() || (!old->isEmpty() && !item.path.isEmpty() && *old != item.path))
		{
			return false;
		}
	}
	return true;
}

bool possibleDraftParent(const QStringList& path, const OrderedJsonObject& baseline, const SavedPaths& saved)
{
	if(isRuleBlock(path) || std::any_of(saved.cbegin(), saved.cend(), [&](const auto& pin) { return isPrefix(pin, path); }))
	{
		return false;
	}
	if(const auto alias = aliasAt(path))
	{
		const auto root = path.mid(0, alias->index + 1);
		const auto group = groupPath(root);
		for(const auto& pin : saved)
		{
			if(!isPrefix(root, pin) && isPrefix(group, groupPath(pin)))
			{
				return false; // A Put under another spelling allows only a whole tombstone here.
			}
		}
	}
	// A tombstone may have missing ancestors, but cannot descend through a scalar in E.
	OrderedJsonValue node(baseline);
	for(const auto& key : path)
	{
		node = node.toObject().value(key);
		if(!node.isObject())
		{
			return node.isUndefined();
		}
	}
	return true;
}

// One whole tombstone per other spelling can coexist with a Put, even a deep Put.
// A deep target cannot hit that shorter tombstone in the forward direction.
bool possibleExtras(const SavedPaths& saved, const QSet<QString>& released, const QSet<QStringList>& groups,
                    const QStringList& extra, qsizetype hiddenTargets, bool draftParent, const OrderedJsonObject& baseline)
{
	qsizetype hidden = 0;
	QSet<QStringList> reverse;
	for(const auto& id : extra)
	{
		const auto path = saved.value(id);
		if(path.isEmpty())
		{
			++hidden;
			continue;
		}
		const auto alias = aliasAt(path);
		if(!alias)
		{
			return false;
		}
		reverse.insert(groupPath(path.mid(0, alias->index + 1)));
	}
	if(reverse.size() > hiddenTargets)
	{
		return false;
	}
	QMap<QStringList, QSet<QString>> spellings;
	for(auto it = saved.cbegin(); it != saved.cend(); ++it)
	{
		const auto alias = aliasAt(*it);
		if(!alias)
		{
			continue;
		}
		const auto root = groupPath(it->mid(0, alias->index + 1));
		if(reverse.contains(root) && !released.contains(it.key()))
		{
			return false;
		}
		spellings[root].insert(it->at(alias->index));
	}
	const ConfigJsonPatcher effective(baseline);
	const auto capacity = [&](const QStringList& path) -> qsizetype {
		const auto alias = *aliasAt(path);
		if(path.size() != alias.index + 1)
		{
			return 0;
		}
		// Even an unpinned spelling present in E cannot also be a saved tombstone.
		const auto parent = effective.orderedValueAt(path.mid(0, alias.index)).toObject();
		const auto occupied = spellings.value(path);
		return std::count_if(alias.names.cbegin(), alias.names.cend(), [&](const auto& name) {
			return !occupied.contains(name) && !parent.contains(name);
		});
	};
	qsizetype available = 0;
	for(const auto& root : reverse)
	{
		const auto free = capacity(root);
		if(free < 1)
		{
			return false;
		}
		available += free - 1;
	}
	for(const auto& path : groups)
	{
		if(hasAlias(path) && !reverse.contains(path))
		{
			available += capacity(path);
		}
	}
	// A remaining redacted target can itself be a whole alias with redacted siblings.
	return hidden <= available || hiddenTargets > reverse.size() || draftParent;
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

} // namespace

bool ConfigEditorController::writable() const
{
	return m_connection.isConnected() && !m_connection.isReadOnly() && m_connection.protocol() == proto::ProtocolVersion;
}

bool ConfigEditorController::canEdit() const
{
	return m_loaded && writable() && (!m_selectedFileSubscribed
	       || (m_edits && m_anchor && (m_edits->status == "ready"_L1 || m_edits->status == "conflict"_L1)));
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

void ConfigEditorController::restoreSavedEdits()
{
	m_releaseIds.clear();
	m_anchor.reset();
	if(m_edits)
	{
		if(const auto root = ConfigJsonPatcher::comparisonRoot(m_baselineRawText))
		{
			m_anchor = *root;
		}
	}
	m_origins.clear();
	m_anchorChanges = m_edits ? m_edits->changes : QList<proto::ConfigChange>{};
	m_changes = m_anchorChanges;
	m_selectionStart = m_selectionEnd = 0;
	clearResetHistory();
}

void ConfigEditorController::clearResetHistory()
{
	++m_draftSerial;
	clearReview();
	m_undo.clear();
	m_redo.clear();
	emit draftEditsChanged();
}

void ConfigEditorController::updateChanges(bool branch)
{
	++m_draftSerial;
	clearReview();
	if(branch)
	{
		m_redo.clear();
	}
	m_changes = m_anchorChanges;
	if(m_edits && m_anchor && m_parseError.isEmpty())
	{
		const auto root = ConfigJsonPatcher::comparisonRoot(m_rawText);
		if(!root)
		{
			setParseError(root.error().message);
			emit draftEditsChanged();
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
		QList<proto::ConfigChange> delta;
		collectChanges(OrderedJsonValue(*m_anchor), OrderedJsonValue(*root), {}, delta);
		for(const auto& change : std::as_const(delta))
		{
			// Keep the ID even if the draft appears to have returned to the upstream value.
			auto found = std::find_if(m_changes.begin(), m_changes.end(), [&](const auto& item) {
				return isPrefix(item.path, change.path);
			});
			if(found == m_changes.end())
			{
				m_changes.append(change);
			}
			else if(found->path == change.path)
			{
				if(!found->id && found->kind == "added"_L1 && change.kind == "removed"_L1)
				{
					m_changes.erase(found);
				}
				else if(change.kind == "removed"_L1 || found->kind == "removed"_L1)
				{
					found->kind = change.kind;
				}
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
	emit draftEditsChanged();
}

QVariantMap ConfigEditorController::resetGroup(const QStringList& path) const
{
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

void ConfigEditorController::setDraftSelection(int start, int end)
{
	m_selectionStart = start;
	m_selectionEnd = end;
}

ConfigEditorController::DraftState ConfigEditorController::draft() const
{
	return {m_rawText, m_releaseIds, m_anchor, m_anchorChanges, m_origins, m_mode, m_selectionStart, m_selectionEnd};
}

void ConfigEditorController::resetOverrides(const QVariantMap& target, bool all)
{
	if(isBusy() || !canEdit() || !m_edits || !m_parseError.isEmpty())
	{
		return;
	}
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
			setErrorText(editError(u"invalid_reset"_s));
			return;
		}
	}
	setErrorText({});
	previewResetTask(m_selectedFile, m_edits->revision, draft(), std::move(selection));
}

bool ConfigEditorController::currentReview(const ResetReview& review) const
{
	if(review.epoch != m_mutationEpoch || review.serial != m_fetchSerial || review.version != m_draftSerial
	   || !canEdit() || !m_edits || review.file != m_selectedFile || review.expected != m_edits->revision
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
		&& currentTarget(review.target, m_changes, *m_edits, m_releaseIds);
}

std::optional<QStringList> ConfigEditorController::extraReleases(const ResetReview& review) const
{
	const auto& preview = review.preview;
	if(preview.file != review.file || preview.revision != review.expected
	   || !ConfigJsonPatcher::parseJsonc(preview.rawText) || !ConfigJsonPatcher::comparisonRoot(preview.rawText))
	{
		return std::nullopt;
	}
	SavedPaths saved;
	const QSet<QString> released(preview.releaseIds.cbegin(), preview.releaseIds.cend());
	for(const auto& pin : review.saved.changes)
	{
		saved.insert(*pin.id, pin.path);
		if(pin.blocked && !released.contains(*pin.id))
		{
			return std::nullopt;
		}
	}
	const auto& previous = review.before.releaseIds;
	if(!released.contains(QSet<QString>(previous.cbegin(), previous.cend()))
	   || !validPreviewChanges(preview.changes, saved)
	   || std::any_of(released.cbegin(), released.cend(), [&](const auto& id) { return !saved.contains(id); }))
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
		return QStringList{};
	}

	qsizetype hiddenTargets = 0;
	QSet<QStringList> groups;
	for(const auto& id : target.ids)
	{
		if(!released.contains(id))
		{
			return std::nullopt;
		}
		const auto path = saved.value(id);
		if(path.isEmpty())
		{
			++hiddenTargets;
		}
		else
		{
			groups.insert(groupPath(path));
		}
	}
	for(const auto& path : target.draftPaths)
	{
		groups.insert(groupPath(path));
	}
	QSet<QString> covered;
	for(auto it = saved.cbegin(); it != saved.cend(); ++it)
	{
		auto path = groupPath(*it);
		while(!path.isEmpty() && !groups.contains(path))
		{
			path.removeLast();
		}
		if(!path.isEmpty())
		{
			if(!released.contains(it.key()))
			{
				return std::nullopt;
			}
			covered.insert(it.key());
		}
	}
	QStringList extra;
	for(const auto& id : preview.releaseIds)
	{
		if(!previous.contains(id) && !target.ids.contains(id) && !covered.contains(id))
		{
			extra.append(id);
		}
	}
	if(extra.isEmpty())
	{
		return extra;
	}
	const bool parent = std::any_of(target.draftPaths.cbegin(), target.draftPaths.cend(), [&](const auto& path) {
		return possibleDraftParent(path, m_baselineRoot, saved);
	});
	if(!possibleExtras(saved, released, groups, extra, hiddenTargets, parent, m_baselineRoot))
	{
		return std::nullopt;
	}
	return extra;
}

QCoro::Task<> ConfigEditorController::previewResetTask(QString file, QString expected, DraftState before, proto::ResetTarget target)
{
	ResetReview review{{}, file, expected, ++m_fetchSerial, m_mutationEpoch, m_draftSerial,
	                   std::move(before), std::move(target), *m_edits, {}, {}};
	const QPointer<ConfigEditorController> self(this);
	const auto current = [&] { return self && review.epoch == m_mutationEpoch && review.serial == m_fetchSerial; };
	setLoading(true);
	if(!current())
	{
		co_return;
	}
	auto result = co_await m_connection.backend().client().previewConfigReset(
		file, expected, review.before.rawText, review.before.releaseIds, review.target);
	if(!current())
	{
		co_return;
	}
	std::optional<QStringList> extra;
	if(result && currentReview(review))
	{
		review.preview = std::move(*result);
		extra = extraReleases(review);
	}
	if(!extra)
	{
		setErrorText(editError(result ? QString() : result.error().code));
	}
	else if(extra->isEmpty())
	{
		adoptReset(std::move(review.before), review.preview);
	}
	else
	{
		review.ticket = QUuid::createUuid().toString(QUuid::WithoutBraces);
		review.extra = std::move(*extra);
		m_resetReview = std::move(review);
		setLoading(false);
		co_return;
	}
	if(current())
	{
		setLoading(false);
	}
}

QVariantMap ConfigEditorController::resetReview() const
{
	if(!m_resetReview)
	{
		return {};
	}
	const auto& review = *m_resetReview;
	const auto hidden = std::count_if(review.saved.changes.cbegin(), review.saved.changes.cend(), [&](const auto& item) {
		return item.path.isEmpty() && review.extra.contains(*item.id);
	});
	return {{u"ticket"_s, review.ticket}, {u"count"_s, int(review.extra.size())}, {u"hiddenCount"_s, int(hidden)}};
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
	if(!currentReview(*m_resetReview) || extraReleases(*m_resetReview) != m_resetReview->extra)
	{
		m_resetReview.reset();
		setErrorText(editError({}));
		emit busyStateChanged();
		return;
	}
	// Consume before notifying; keep operations locked while installing the new anchor and history.
	auto review = std::move(*m_resetReview);
	m_resetReview.reset();
	m_loading = true;
	adoptReset(std::move(review.before), review.preview);
	if(review.epoch == m_mutationEpoch && review.serial == m_fetchSerial)
	{
		setLoading(false);
	}
}

void ConfigEditorController::adoptReset(DraftState before, const proto::ConfigResetPreview& preview)
{
	if(!applyResetDraft(preview))
	{
		setErrorText(editError({}));
		return;
	}
	m_undo.append(ResetStep{std::move(before), draft()});
	if(m_undo.size() > MaxResetSteps)
	{
		m_undo.removeFirst();
	}
	emit draftEditsChanged();
}

bool ConfigEditorController::applyResetDraft(const proto::ConfigResetPreview& preview)
{
	const auto parsed = ConfigJsonPatcher::parseJsonc(preview.rawText);
	const auto anchor = ConfigJsonPatcher::comparisonRoot(preview.rawText);
	if(!parsed || !anchor)
	{
		return false;
	}
	const auto mode = m_mode == "visual"_L1 && !visualRoundTripSafe(preview.rawText) ? u"json"_s : m_mode;
	m_redo.clear();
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
	restoreDraft({preview.rawText, preview.releaseIds, *anchor, preview.changes, origins, mode}, parsed->orderedRoot());
	return true;
}

void ConfigEditorController::restoreDraft(const DraftState& state, const OrderedJsonObject& root)
{
	const bool changedMode = m_mode != state.mode;
	m_mode = state.mode;
	m_rawText = state.rawText;
	m_releaseIds = state.releaseIds;
	m_anchor = state.anchor;
	m_origins = state.origins;
	m_anchorChanges = state.changes;
	setDraftSelection(state.start, state.end);
	m_patcher.setOrderedRoot(root);
	setParseError({});
	setErrorText({});
	++m_revision;
	updateDirty(m_rawText != m_baselineRawText);
	updateChanges(false);
	if(changedMode)
	{
		emit modeChanged();
	}
	emit parsedChanged();
	emit rawTextChanged();
	emit draftReplaced(state.start, state.end);
}

void ConfigEditorController::undoReset(bool redo)
{
	auto& from = redo ? m_redo : m_undo;
	auto& to = redo ? m_undo : m_redo;
	if(isBusy() || !canEdit() || from.isEmpty() || !m_parseError.isEmpty())
	{
		return;
	}
	// Coalesce ordinary edits between two reset boundaries. Undo them separately
	// before crossing the reset; keep the exact edited state for redo, even if
	// the native text undo stack is cleared when replacing the document.
	const bool ordinary = !redo && (m_rawText != from.last().after.rawText || m_releaseIds != from.last().after.releaseIds);
	auto step = ordinary ? ResetStep{from.last().after, draft()} : from.last();
	const auto& destination = redo ? step.after : step.before;
	const auto checked = ConfigJsonPatcher::parseJsonc(destination.rawText);
	if(!checked)
	{
		return;
	}
	if(!ordinary)
	{
		from.removeLast();
	}
	restoreDraft(destination, checked->orderedRoot());
	to.append(std::move(step));
	if(to.size() > MaxResetSteps)
	{
		to.removeFirst();
	}
	emit draftEditsChanged();
}

} // namespace refgui::workspace
