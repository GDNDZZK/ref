#include "proto/request.h"

#include "proto/notify_kind.h"

#include <QJsonArray>

using namespace Qt::StringLiterals;

namespace refgui::proto::request
{
namespace
{

QJsonObject op(const QString& name)
{
	return {{u"op"_s, name}};
}

// An op about one session.
QJsonObject sessionOp(const QString& name, const QString& sessionId)
{
	QJsonObject json = op(name);
	json.insert(u"session_id"_s, sessionId);
	return json;
}

QJsonObject toJson(const ModelRef& model)
{
	QJsonObject json{{u"provider"_s, model.provider}, {u"model"_s, model.model}};
	if(model.variant)
	{
		json.insert(u"variant"_s, *model.variant);
	}
	return json;
}

QJsonArray toJson(const QList<NotifyFrame::Kind>& kinds)
{
	QJsonArray json;
	for(const NotifyFrame::Kind kind : kinds)
	{
		json.append(notifyKindName(kind));
	}
	return json;
}

QJsonObject toJson(const SessionGoal& goal)
{
	QJsonObject json;
	if(!goal.text.isEmpty())
	{
		json.insert(u"text"_s, goal.text);
	}
	if(!goal.files.isEmpty())
	{
		json.insert(u"files"_s, QJsonArray::fromStringList(goal.files));
	}
	return json;
}

QJsonObject toJson(const GoalUpdate& goal)
{
	QJsonObject json;
	if(goal.text)
	{
		json.insert(u"text"_s, *goal.text);
	}
	if(goal.files)
	{
		json.insert(u"files"_s, QJsonArray::fromStringList(*goal.files));
	}
	return json;
}

QJsonObject toJson(const ConfigSubscriptionInput& subscription)
{
	QJsonObject json{
		{u"url"_s, subscription.url},
		{u"auto_update"_s, subscription.autoUpdate},
		{u"interval_minutes"_s, subscription.intervalMinutes},
	};
	if(subscription.name && !subscription.name->isEmpty())
	{
		json.insert(u"name"_s, *subscription.name);
	}
	if(subscription.updateOnStartup)
	{
		json.insert(u"update_on_startup"_s, *subscription.updateOnStartup);
	}
	return json;
}

} // namespace

QJsonObject hello(const QString& client,
                  const QString& cwd,
                  const QString& token,
                  const QList<NotifyFrame::Kind>& notify,
                  std::optional<qint64> clientPid,
                  const QStringList& relaunchArgs,
                  const QString& clientCwd)
{
	QJsonObject json = op(u"hello"_s);
	json.insert(u"client"_s, client);
	json.insert(u"version"_s, ProtocolVersion);
	json.insert(u"cwd"_s, cwd);
	json.insert(u"token"_s, token);
	json.insert(u"notify"_s, toJson(notify));
	if(clientPid)
	{
		json.insert(u"client_pid"_s, *clientPid);
	}
	if(!relaunchArgs.isEmpty())
	{
		json.insert(u"relaunch_args"_s, QJsonArray::fromStringList(relaunchArgs));
	}
	if(!clientCwd.isEmpty())
	{
		json.insert(u"client_cwd"_s, clientCwd);
	}
	return json;
}

QJsonObject createSession(const QString& cwd,
                          const std::optional<QString>& agent,
                          const std::optional<ModelRef>& model,
                          const std::optional<SessionGoal>& goal)
{
	QJsonObject json = op(u"create_session"_s);
	json.insert(u"cwd"_s, cwd);
	if(agent)
	{
		json.insert(u"agent"_s, *agent);
	}
	if(model)
	{
		json.insert(u"model"_s, toJson(*model));
	}
	if(goal && !goal->isEmpty())
	{
		json.insert(u"goal"_s, toJson(*goal));
	}
	return json;
}

QJsonObject attach(const QString& sessionId,
                   bool foreground,
                   std::optional<int> limit,
                   const std::optional<GoalUpdate>& goal)
{
	QJsonObject json = sessionOp(u"attach"_s, sessionId);
	json.insert(u"foreground"_s, foreground);
	if(limit)
	{
		json.insert(u"limit"_s, *limit);
	}
	if(goal && !goal->isEmpty())
	{
		json.insert(u"goal"_s, toJson(*goal));
	}
	return json;
}

QJsonObject detach(const QString& sessionId)
{
	return sessionOp(u"detach"_s, sessionId);
}

QJsonObject listSessions()
{
	return op(u"list_sessions"_s);
}

QJsonObject listHistory(const QString& cwd, int limit, const QString& creator, const QString& query, int offset, bool excludeLive)
{
	QJsonObject json = op(u"list_history"_s);
	json.insert(u"cwd"_s, cwd);
	json.insert(u"limit"_s, limit);
	if(offset > 0)
	{
		json.insert(u"offset"_s, offset);
	}
	if(excludeLive)
	{
		json.insert(u"exclude_live"_s, true);
	}
	if(!creator.isEmpty())
	{
		json.insert(u"creator"_s, creator);
	}
	if(!query.isEmpty())
	{
		json.insert(u"query"_s, query);
	}
	return json;
}

QJsonObject resolveSessions(const QStringList& queries)
{
	QJsonObject json = op(u"resolve_sessions"_s);
	json.insert(u"queries"_s, QJsonArray::fromStringList(queries));
	return json;
}

QJsonObject prompt(const QString& sessionId, const QString& text, const QList<ImageData>& images)
{
	QJsonArray imagesJson;
	for(const ImageData& image : images)
	{
		imagesJson.append(QJsonObject{{u"mime"_s, image.mime}, {u"data"_s, image.data}});
	}
	QJsonObject json = sessionOp(u"prompt"_s, sessionId);
	json.insert(u"text"_s, text);
	json.insert(u"images"_s, imagesJson);
	return json;
}

QJsonObject removeQueued(const QString& sessionId, const QString& messageId)
{
	QJsonObject json = sessionOp(u"remove_queued"_s, sessionId);
	json.insert(u"message_id"_s, messageId);
	return json;
}

QJsonObject undo(const QString& sessionId, const std::optional<QString>& messageId)
{
	QJsonObject json = sessionOp(u"undo"_s, sessionId);
	if(messageId)
	{
		json.insert(u"message_id"_s, *messageId);
	}
	return json;
}

QJsonObject shell(const QString& sessionId, const QString& command)
{
	QJsonObject json = sessionOp(u"shell"_s, sessionId);
	json.insert(u"command"_s, command);
	return json;
}

QJsonObject listFiles(const QString& cwd, const QString& query, int limit)
{
	QJsonObject json = op(u"list_files"_s);
	json.insert(u"cwd"_s, cwd);
	json.insert(u"query"_s, query);
	json.insert(u"limit"_s, limit);
	return json;
}

QJsonObject expandCommand(const QString& name, const QString& args, const QString& cwd)
{
	QJsonObject json = op(u"expand_command"_s);
	json.insert(u"name"_s, name);
	json.insert(u"args"_s, args);
	json.insert(u"cwd"_s, cwd);
	return json;
}

QJsonObject setNotify(const QList<NotifyFrame::Kind>& kinds)
{
	QJsonObject json = op(u"set_notify"_s);
	json.insert(u"kinds"_s, toJson(kinds));
	return json;
}

QJsonObject setFocus(bool focused, const QStringList& sessions)
{
	QJsonObject json = op(u"set_focus"_s);
	json.insert(u"focused"_s, focused);
	json.insert(u"sessions"_s, QJsonArray::fromStringList(sessions));
	return json;
}

QJsonObject abort(const QString& sessionId)
{
	return sessionOp(u"abort"_s, sessionId);
}

QJsonObject permissionReply(const QString& sessionId, const QString& callId, bool allow, bool always)
{
	QJsonObject json = sessionOp(u"permission_reply"_s, sessionId);
	json.insert(u"call_id"_s, callId);
	json.insert(u"allow"_s, allow);
	json.insert(u"always"_s, always);
	return json;
}

QJsonObject questionReply(const QString& sessionId, const QString& callId, const std::optional<QList<QStringList>>& answers)
{
	QJsonObject json = sessionOp(u"question_reply"_s, sessionId);
	json.insert(u"call_id"_s, callId);
	if(!answers)
	{
		json.insert(u"answers"_s, QJsonValue::Null);
		return json;
	}
	QJsonArray list;
	for(const QStringList& entry : *answers)
	{
		list.append(QJsonArray::fromStringList(entry));
	}
	json.insert(u"answers"_s, list);
	return json;
}

QJsonObject getConfig(const std::optional<QString>& cwd)
{
	QJsonObject json = op(u"get_config"_s);
	if(cwd)
	{
		json.insert(u"cwd"_s, *cwd);
	}
	return json;
}

QJsonObject watchAll(bool enabled)
{
	QJsonObject json = op(u"watch_all"_s);
	json.insert(u"enabled"_s, enabled);
	return json;
}

QJsonObject setModel(const QString& sessionId, const ModelRef& model)
{
	QJsonObject json = sessionOp(u"set_model"_s, sessionId);
	json.insert(u"model"_s, toJson(model));
	return json;
}

QJsonObject setAgent(const QString& sessionId, const QString& agent)
{
	QJsonObject json = sessionOp(u"set_agent"_s, sessionId);
	json.insert(u"agent"_s, agent);
	return json;
}

QJsonObject setVariant(const QString& sessionId, const std::optional<QString>& variant)
{
	QJsonObject json = sessionOp(u"set_variant"_s, sessionId);
	if(variant)
	{
		json.insert(u"variant"_s, *variant);
	}
	return json;
}

QJsonObject rename(const QString& sessionId, const QString& name)
{
	QJsonObject json = sessionOp(u"rename"_s, sessionId);
	json.insert(u"name"_s, name);
	return json;
}

QJsonObject setTitle(const QString& sessionId, const QString& title)
{
	QJsonObject json = sessionOp(u"set_title"_s, sessionId);
	json.insert(u"title"_s, title);
	return json;
}

QJsonObject setPinned(const QString& sessionId, bool pinned)
{
	QJsonObject json = sessionOp(u"set_pinned"_s, sessionId);
	json.insert(u"pinned"_s, pinned);
	return json;
}

QJsonObject setGoal(const QString& sessionId, const std::optional<SessionGoal>& goal)
{
	QJsonObject json = sessionOp(u"set_goal"_s, sessionId);
	if(goal && !goal->isEmpty())
	{
		json.insert(u"goal"_s, toJson(*goal));
	}
	return json;
}

QJsonObject setCwd(const QString& sessionId, const QString& path)
{
	QJsonObject json = sessionOp(u"set_cwd"_s, sessionId);
	json.insert(u"path"_s, path);
	return json;
}

QJsonObject compact(const QString& sessionId)
{
	return sessionOp(u"compact"_s, sessionId);
}

QJsonObject close(const QString& sessionId)
{
	return sessionOp(u"close"_s, sessionId);
}

QJsonObject deleteSession(const QString& sessionId)
{
	return sessionOp(u"delete"_s, sessionId);
}

QJsonObject exportTranscript(const QString& sessionId, const QString& path)
{
	QJsonObject json = sessionOp(u"export"_s, sessionId);
	json.insert(u"path"_s, path);
	return json;
}

QJsonObject peerCommand(const QString& sessionId, const QString& command, const QString& args)
{
	QJsonObject json = sessionOp(u"peer_command"_s, sessionId);
	json.insert(u"command"_s, command);
	json.insert(u"args"_s, args);
	return json;
}

QJsonObject mcpStatus(const std::optional<QString>& cwd)
{
	QJsonObject json = op(u"mcp_status"_s);
	if(cwd)
	{
		json.insert(u"cwd"_s, *cwd);
	}
	return json;
}

QJsonObject listDirs(const QString& path, const std::optional<QString>& cwd, bool includeFiles)
{
	QJsonObject json = op(u"list_dirs"_s);
	json.insert(u"path"_s, path);
	if(cwd)
	{
		json.insert(u"cwd"_s, *cwd);
	}
	json.insert(u"include_files"_s, includeFiles);
	return json;
}

QJsonObject reloadConfig(const std::optional<QString>& cwd)
{
	QJsonObject json = op(u"reload_config"_s);
	if(cwd)
	{
		json.insert(u"cwd"_s, *cwd);
	}
	return json;
}

QJsonObject getConfigFiles(const std::optional<QString>& file, const std::optional<QString>& cwd)
{
	QJsonObject json = op(u"get_config_files"_s);
	if(file)
	{
		json.insert(u"file"_s, *file);
	}
	if(cwd)
	{
		json.insert(u"cwd"_s, *cwd);
	}
	return json;
}

QJsonObject previewConfigReset(const QString& file, const QString& expectedRevision, const QString& content,
                               const QStringList& releaseIds, const ResetTarget& target)
{
	QJsonObject json = op(u"preview_config_reset"_s);
	json.insert(u"file"_s, file);
	json.insert(u"expected_revision"_s, expectedRevision);
	json.insert(u"content"_s, content);
	json.insert(u"release_ids"_s, QJsonArray::fromStringList(releaseIds));
	QJsonObject selection{{u"kind"_s, target.all ? u"all"_s : u"items"_s}};
	if(!target.all)
	{
		QJsonArray paths;
		for(const auto& path : target.draftPaths)
		{
			paths.append(QJsonArray::fromStringList(path));
		}
		selection.insert(u"ids"_s, QJsonArray::fromStringList(target.ids));
		selection.insert(u"draft_paths"_s, paths);
	}
	json.insert(u"target"_s, selection);
	return json;
}

QJsonObject saveConfigFile(const QString& file, const QString& content, const std::optional<QString>& cwd,
    const std::optional<QString>& expectedRevision, const QStringList& releaseIds)
{
	QJsonObject json = op(u"save_config_file"_s);
	json.insert(u"file"_s, file);
	json.insert(u"content"_s, content);
	if(cwd)
	{
		json.insert(u"cwd"_s, *cwd);
	}
	if(expectedRevision)
	{
		json.insert(u"expected_revision"_s, *expectedRevision);
	}
	if(!releaseIds.isEmpty())
	{
		json.insert(u"release_ids"_s, QJsonArray::fromStringList(releaseIds));
	}
	return json;
}

QJsonObject createConfigFile(const std::optional<QString>& label,
                             bool cloneCurrent,
                             const std::optional<QString>& content,
                             const std::optional<QString>& cwd,
                             const std::optional<QString>& file,
                             const std::optional<ConfigSubscriptionInput>& subscription)
{
	QJsonObject json = op(u"create_config_file"_s);
	if(label)
	{
		json.insert(u"label"_s, *label);
	}
	json.insert(u"clone_current"_s, cloneCurrent);
	if(content)
	{
		json.insert(u"content"_s, *content);
	}
	if(cwd)
	{
		json.insert(u"cwd"_s, *cwd);
	}
	if(file && !file->isEmpty())
	{
		json.insert(u"file"_s, *file);
	}
	if(subscription)
	{
		json.insert(u"subscription"_s, toJson(*subscription));
	}
	return json;
}

QJsonObject selectConfigFile(const QString& file, const std::optional<QString>& cwd)
{
	QJsonObject json = op(u"select_config_file"_s);
	json.insert(u"file"_s, file);
	if(cwd)
	{
		json.insert(u"cwd"_s, *cwd);
	}
	return json;
}

QJsonObject deleteConfigFile(const QString& file, const std::optional<QString>& cwd,
    const std::optional<QString>& expectedRevision)
{
	QJsonObject json = op(u"delete_config_file"_s);
	json.insert(u"file"_s, file);
	if(cwd)
	{
		json.insert(u"cwd"_s, *cwd);
	}
	if(expectedRevision)
	{
		json.insert(u"expected_revision"_s, *expectedRevision);
	}
	return json;
}

QJsonObject setConfigSubscription(const QString& file,
                                  const std::optional<ConfigSubscriptionInput>& subscription,
                                  const std::optional<QString>& cwd,
    const std::optional<QString>& expectedRevision)
{
	QJsonObject json = op(u"set_config_subscription"_s);
	json.insert(u"file"_s, file);
	if(subscription)
	{
		json.insert(u"subscription"_s, toJson(*subscription));
	}
	if(cwd)
	{
		json.insert(u"cwd"_s, *cwd);
	}
	if(expectedRevision)
	{
		json.insert(u"expected_revision"_s, *expectedRevision);
	}
	return json;
}

QJsonObject refreshConfigSubscription(const QString& file, const std::optional<QString>& cwd)
{
	QJsonObject json = op(u"refresh_config_subscription"_s);
	json.insert(u"file"_s, file);
	if(cwd)
	{
		json.insert(u"cwd"_s, *cwd);
	}
	return json;
}

QJsonObject listBinaries(const QString& query, const std::optional<int>& limit)
{
	QJsonObject json = op(u"list_binaries"_s);
	json.insert(u"query"_s, query);
	if(limit)
	{
		json.insert(u"limit"_s, *limit);
	}
	return json;
}

QJsonObject completeShell(const QString& cwd, const QString& line, const std::optional<int>& cursor, const std::optional<int>& limit)
{
	QJsonObject json = op(u"complete_shell"_s);
	json.insert(u"cwd"_s, cwd);
	json.insert(u"line"_s, line);
	if(cursor)
	{
		json.insert(u"cursor"_s, *cursor);
	}
	if(limit)
	{
		json.insert(u"limit"_s, *limit);
	}
	return json;
}

QJsonObject messages(const QString& sessionId, const QString& before, int limit)
{
	QJsonObject json = sessionOp(u"messages"_s, sessionId);
	json.insert(u"before"_s, before);
	json.insert(u"limit"_s, limit);
	return json;
}

QJsonObject messagesRange(const QString& sessionId, quint64 startSeq, quint64 endSeq, std::optional<int> limit)
{
	QJsonObject json = sessionOp(u"messages"_s, sessionId);
	json.insert(u"start_seq"_s, static_cast<qint64>(startSeq));
	json.insert(u"end_seq"_s, static_cast<qint64>(endSeq));
	if(limit)
	{
		json.insert(u"limit"_s, *limit);
	}
	return json;
}

QJsonObject getImage(const QString& sessionId, const QString& imageId)
{
	QJsonObject json = sessionOp(u"get_image"_s, sessionId);
	json.insert(u"image_id"_s, imageId);
	return json;
}

QJsonObject getGoalFile(const QString& sessionId, const QString& messageId, const QString& callId, const QString& path)
{
	QJsonObject json = sessionOp(u"get_goal_file"_s, sessionId);
	json.insert(u"message_id"_s, messageId);
	json.insert(u"call_id"_s, callId);
	json.insert(u"path"_s, path);
	return json;
}

QJsonObject retryNow(const QString& sessionId)
{
	return sessionOp(u"retry_now"_s, sessionId);
}

QJsonObject runToolNow(const QString& sessionId, const QString& callId)
{
	QJsonObject json = sessionOp(u"run_tool_now"_s, sessionId);
	if(!callId.isEmpty())
	{
		json.insert(u"call_id"_s, callId);
	}
	return json;
}

QJsonObject listGroups()
{
	return op(u"list_groups"_s);
}

QJsonObject stashAll(const std::optional<QString>& name)
{
	QJsonObject json = op(u"stash_all"_s);
	if(name)
	{
		json.insert(u"name"_s, *name);
	}
	return json;
}

QJsonObject createGroup(const std::optional<QString>& name, const QStringList& sessionIds, bool stashLive)
{
	QJsonObject json = op(u"create_group"_s);
	if(name)
	{
		json.insert(u"name"_s, *name);
	}
	json.insert(u"session_ids"_s, QJsonArray::fromStringList(sessionIds));
	json.insert(u"stash_live"_s, stashLive);
	return json;
}

QJsonObject renameGroup(const QString& groupId, const QString& name)
{
	QJsonObject json = op(u"rename_group"_s);
	json.insert(u"group_id"_s, groupId);
	json.insert(u"name"_s, name);
	return json;
}

QJsonObject setGroupLocked(const QString& groupId, bool locked)
{
	QJsonObject json = op(u"set_group_locked"_s);
	json.insert(u"group_id"_s, groupId);
	json.insert(u"locked"_s, locked);
	return json;
}

QJsonObject deleteGroup(const QString& groupId)
{
	QJsonObject json = op(u"delete_group"_s);
	json.insert(u"group_id"_s, groupId);
	return json;
}

QJsonObject addToGroup(const QString& groupId, const QString& sessionId, const std::optional<quint32>& position, bool stashLive)
{
	QJsonObject json = op(u"add_to_group"_s);
	json.insert(u"group_id"_s, groupId);
	json.insert(u"session_id"_s, sessionId);
	if(position)
	{
		json.insert(u"position"_s, static_cast<qint64>(*position));
	}
	json.insert(u"stash_live"_s, stashLive);
	return json;
}

QJsonObject moveGroupMember(const std::optional<QString>& fromGroupId,
                            const QString& toGroupId,
                            const QString& sessionId,
                            quint32 position,
                            bool stashLive)
{
	QJsonObject json = op(u"move_group_member"_s);
	if(fromGroupId)
	{
		json.insert(u"from_group_id"_s, *fromGroupId);
	}
	json.insert(u"to_group_id"_s, toGroupId);
	json.insert(u"session_id"_s, sessionId);
	json.insert(u"position"_s, static_cast<qint64>(position));
	json.insert(u"stash_live"_s, stashLive);
	return json;
}

QJsonObject removeFromGroup(const QString& groupId, const QString& sessionId)
{
	QJsonObject json = op(u"remove_from_group"_s);
	json.insert(u"group_id"_s, groupId);
	json.insert(u"session_id"_s, sessionId);
	return json;
}

QJsonObject mergeGroups(const QString& sourceGroupId, const QString& targetGroupId)
{
	QJsonObject json = op(u"merge_groups"_s);
	json.insert(u"source_group_id"_s, sourceGroupId);
	json.insert(u"target_group_id"_s, targetGroupId);
	return json;
}

QJsonObject restoreGroup(const QString& groupId)
{
	QJsonObject json = op(u"restore_group"_s);
	json.insert(u"group_id"_s, groupId);
	return json;
}

QJsonObject restoreGroupMember(const QString& groupId, const QString& sessionId)
{
	QJsonObject json = op(u"restore_group_member"_s);
	json.insert(u"group_id"_s, groupId);
	json.insert(u"session_id"_s, sessionId);
	return json;
}

QJsonObject answerRestore(bool accept)
{
	QJsonObject json = op(u"answer_restore"_s);
	json.insert(u"accept"_s, accept);
	return json;
}

QJsonObject getUpdateStatus()
{
	return op(u"get_update_status"_s);
}

QJsonObject checkUpdate(bool force, std::optional<bool> includePrerelease)
{
	QJsonObject json = op(u"check_update"_s);
	json.insert(u"force"_s, force);
	if(includePrerelease)
	{
		json.insert(u"include_prerelease"_s, *includePrerelease);
	}
	return json;
}

QJsonObject listReleases(std::optional<int> page,
                         std::optional<int> perPage,
                         std::optional<bool> includePrerelease,
                         std::optional<bool> summaryOnly)
{
	QJsonObject json = op(u"list_releases"_s);
	const bool isSummaryOnly = summaryOnly.value_or(false);
	if(!isSummaryOnly)
	{
		if(page && *page > 0)
		{
			json.insert(u"page"_s, *page);
		}
		if(perPage && *perPage > 0)
		{
			json.insert(u"per_page"_s, *perPage);
		}
	}
	if(includePrerelease)
	{
		json.insert(u"include_prerelease"_s, *includePrerelease);
	}
	if(summaryOnly)
	{
		json.insert(u"summary_only"_s, *summaryOnly);
	}
	return json;
}

QJsonObject getReleaseNotes(const QString& tag)
{
	QJsonObject json = op(u"get_release_notes"_s);
	json.insert(u"tag"_s, tag);
	return json;
}

QJsonObject applyUpdate(const QString& tag, std::optional<bool> includePrerelease)
{
	QJsonObject json = op(u"apply_update"_s);
	if(!tag.isEmpty())
	{
		json.insert(u"tag"_s, tag);
	}
	if(includePrerelease)
	{
		json.insert(u"include_prerelease"_s, *includePrerelease);
	}
	return json;
}

QJsonObject ackUpdated()
{
	return op(u"ack_updated"_s);
}

QJsonObject shutdown()
{
	return op(u"shutdown"_s);
}

QJsonObject ping()
{
	return op(u"ping"_s);
}

} // namespace refgui::proto::request
