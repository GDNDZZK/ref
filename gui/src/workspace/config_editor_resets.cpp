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
	return writable() && (!m_selectedFileSubscribed || (m_edits && (m_edits->status == "ready"_L1 || m_edits->status == "conflict"_L1)));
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
	m_anchor = m_baselineRoot;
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
	if(m_edits && m_parseError.isEmpty())
	{
		QList<proto::ConfigChange> delta;
		collectChanges(OrderedJsonValue(m_anchor), OrderedJsonValue(m_patcher.orderedRoot()), {}, delta);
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
	return {m_rawText, m_releaseIds, m_anchor, m_anchorChanges, m_mode, m_selectionStart, m_selectionEnd};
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
	for(const auto& item : std::as_const(m_edits->changes))
	{
		if(item.id)
		{
			saved.insert(*item.id);
		}
	}
	const QSet<QString> released(result->releaseIds.cbegin(), result->releaseIds.cend());
	const auto required = before.releaseIds + target.ids;
	if(!saved.contains(released) || (target.all && saved != released)
	   || !released.contains(QSet<QString>(required.cbegin(), required.cend()))
	   || std::any_of(result->changes.cbegin(), result->changes.cend(), [&](const auto& item) {
		   return item.id && !saved.contains(*item.id);
	   }))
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
	if(!parsed)
	{
		return false;
	}
	const auto mode = m_mode == "visual"_L1 && !visualRoundTripSafe(preview.rawText) ? u"json"_s : m_mode;
	m_redo.clear();
	restoreDraft({preview.rawText, preview.releaseIds, parsed->orderedRoot(), preview.changes, mode}, parsed->orderedRoot());
	return true;
}

void ConfigEditorController::restoreDraft(const DraftState& state, const OrderedJsonObject& root)
{
	const bool changedMode = m_mode != state.mode;
	m_mode = state.mode;
	m_rawText = state.rawText;
	m_releaseIds = state.releaseIds;
	m_anchor = state.anchor;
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
	const auto checked = ConfigJsonPatcher::parseJsonc(redo ? from.last().after.rawText : from.last().before.rawText);
	if(!checked)
	{
		return;
	}
	auto step = from.takeLast();
	if(!redo)
	{
		step.after = draft();
	}
	restoreDraft(redo ? step.after : step.before, checked->orderedRoot());
	to.append(std::move(step));
	emit draftEditsChanged();
}

} // namespace refgui::workspace
