#include "workspace/config_editor_controller.h"

#include <QPointer>
#include <QSet>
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
	m_undo.clear();
	m_redo.clear();
	emit draftEditsChanged();
}

void ConfigEditorController::updateChanges(bool branch)
{
	++m_draftSerial;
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
		// Flushing a child editor may have renamed or removed the selected row.
		const auto current = [&](const auto& matches) {
			return std::any_of(m_changes.cbegin(), m_changes.cend(), matches);
		};
		for(const auto& id : std::as_const(selection.ids))
		{
			if(!current([&](const auto& item) { return item.id == id; }))
			{
				setErrorText(editError(u"invalid_reset"_s));
				return;
			}
		}
		for(const auto& path : std::as_const(selection.draftPaths))
		{
			if(path.isEmpty() || !current([&](const auto& item) { return !item.id && item.path == path; }))
			{
				setErrorText(editError(u"invalid_reset"_s));
				return;
			}
		}
		if(selection.ids.isEmpty() && selection.draftPaths.isEmpty())
		{
			return;
		}
	}
	setErrorText({});
	previewResetTask(m_selectedFile, m_edits->revision, draft(), std::move(selection));
}

QCoro::Task<> ConfigEditorController::previewResetTask(QString file, QString expected, DraftState before, proto::ResetTarget target)
{
	const int serial = ++m_fetchSerial;
	const int epoch = m_mutationEpoch;
	const auto version = m_draftSerial;
	const QPointer<ConfigEditorController> self(this);
	setLoading(true);
	const auto result = co_await m_connection.backend().client().previewConfigReset(
		file, expected, before.rawText, before.releaseIds, target);
	if(!self || epoch != m_mutationEpoch || serial != m_fetchSerial)
	{
		co_return;
	}
	setLoading(false);
	if(!result || !canEdit() || version != m_draftSerial || m_selectedFile != file || expectedRevision() != expected
	   || result->file != file || result->revision != expected)
	{
		setErrorText(editError(result ? QString() : result.error().code));
		co_return;
	}
	QSet<QString> saved;
	QMap<QString, QStringList> savedPaths;
	for(const auto& item : std::as_const(m_edits->changes))
	{
		if(item.id)
		{
			saved.insert(*item.id);
			savedPaths.insert(*item.id, item.path);
		}
	}
	const QSet<QString> released(result->releaseIds.cbegin(), result->releaseIds.cend());
	const auto required = before.releaseIds + target.ids;
	QSet<QString> seen;
	const auto invalidChange = [&](const auto& item) {
		if(!item.id)
		{
			return item.path.isEmpty();
		}
		if(!saved.contains(*item.id) || released.contains(*item.id) || seen.contains(*item.id))
		{
			return true;
		}
		const auto path = savedPaths.value(*item.id);
		if(!path.isEmpty() && !item.path.isEmpty() && path != item.path)
		{
			return true;
		}
		seen.insert(*item.id);
		return false;
	};
	// Alias groups can release hidden siblings. Visible unrelated saved paths cannot
	// disappear from the release ledger or be silently added by another preview.
	const bool onlyRules = std::all_of(target.ids.cbegin(), target.ids.cend(), [&](const auto& id) {
		return isRuleBlock(savedPaths.value(id));
	}) && std::all_of(target.draftPaths.cbegin(), target.draftPaths.cend(), isRuleBlock);
	const auto unexpected = [&](const auto& item) {
		if(target.all || !item.id || !released.contains(*item.id) || required.contains(*item.id))
		{
			return false;
		}
		if(item.path.isEmpty())
		{
			return onlyRules;
		}
		for(const auto& path : std::as_const(target.draftPaths))
		{
			if(isPrefix(path, item.path))
			{
				return false;
			}
		}
		return true;
	};
	if(released.size() != result->releaseIds.size() || !saved.contains(released)
	   || (target.all && (saved != released || !result->changes.isEmpty()))
	   || !released.contains(QSet<QString>(required.cbegin(), required.cend()))
	   || std::any_of(m_edits->changes.cbegin(), m_edits->changes.cend(), unexpected)
	   || std::any_of(result->changes.cbegin(), result->changes.cend(), invalidChange))
	{
		setErrorText(editError({}));
		co_return;
	}
	if(!applyResetDraft(*result))
	{
		setErrorText(editError({}));
		co_return;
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
