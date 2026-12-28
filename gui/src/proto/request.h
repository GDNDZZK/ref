#pragma once

#include "proto/types.h"

#include <QJsonObject>
#include <QList>
#include <QString>
#include <QStringList>

#include <optional>

// Request bodies, `{"op": ..., ...}`. The client adds the correlation id when it sends one.
namespace refgui::proto::request
{

// `notify`: the kinds of system notification this connection wants (none by default).
QJsonObject hello(const QString& client,
                  const QString& cwd,
                  const QString& token,
                  const QList<NotifyFrame::Kind>& notify = {},
                  std::optional<qint64> clientPid = std::nullopt,
                  const QStringList& relaunchArgs = {},
                  const QString& clientCwd = {});
QJsonObject createSession(const QString& cwd,
                          const std::optional<QString>& agent,
                          const std::optional<ModelRef>& model,
                          const std::optional<SessionGoal>& goal = std::nullopt);
QJsonObject attach(const QString& sessionId,
                   bool foreground,
                   std::optional<int> limit = std::nullopt,
                   const std::optional<GoalUpdate>& goal = std::nullopt);
QJsonObject detach(const QString& sessionId);
QJsonObject listSessions();
QJsonObject listHistory(const QString& cwd, int limit, const QString& creator = {}, const QString& query = {}, int offset = 0, bool excludeLive = false);
QJsonObject resolveSessions(const QStringList& queries);
QJsonObject prompt(const QString& sessionId, const QString& text, const QList<ImageData>& images = {});
QJsonObject removeQueued(const QString& sessionId, const QString& messageId);
// Takes back the last human prompt and what came after it, or with `messageId` that message and what followed.
QJsonObject undo(const QString& sessionId, const std::optional<QString>& messageId);
QJsonObject shell(const QString& sessionId, const QString& command);
QJsonObject listFiles(const QString& cwd, const QString& query, int limit);
QJsonObject expandCommand(const QString& name, const QString& args, const QString& cwd);
QJsonObject setNotify(const QList<NotifyFrame::Kind>& kinds);
QJsonObject setFocus(bool focused, const QStringList& sessions);
QJsonObject abort(const QString& sessionId);
QJsonObject permissionReply(const QString& sessionId, const QString& callId, bool allow, bool always);
// One list of answers per question; none dismisses the questions.
QJsonObject questionReply(const QString& sessionId, const QString& callId, const std::optional<QList<QStringList>>& answers);
QJsonObject getConfig(const std::optional<QString>& cwd = {});
QJsonObject watchAll(bool enabled);
QJsonObject setModel(const QString& sessionId, const ModelRef& model);
QJsonObject setAgent(const QString& sessionId, const QString& agent);
// An empty `variant` rotates to the model's next one.
QJsonObject setVariant(const QString& sessionId, const std::optional<QString>& variant);
QJsonObject rename(const QString& sessionId, const QString& name);
QJsonObject setTitle(const QString& sessionId, const QString& title);
QJsonObject setPinned(const QString& sessionId, bool pinned);
QJsonObject setGoal(const QString& sessionId, const std::optional<SessionGoal>& goal);
QJsonObject setCwd(const QString& sessionId, const QString& path);
QJsonObject compact(const QString& sessionId);
QJsonObject close(const QString& sessionId);
QJsonObject deleteSession(const QString& sessionId);
QJsonObject exportTranscript(const QString& sessionId, const QString& path);
QJsonObject peerCommand(const QString& sessionId, const QString& command, const QString& args);
QJsonObject mcpStatus(const std::optional<QString>& cwd);
QJsonObject listDirs(const QString& path, const std::optional<QString>& cwd = {}, bool includeFiles = false);
QJsonObject reloadConfig(const std::optional<QString>& cwd = {});
QJsonObject getConfigFiles(const std::optional<QString>& file = {}, const std::optional<QString>& cwd = {});
QJsonObject previewConfigReset(const QString& file, const QString& expectedRevision, const QString& content,
                               const QStringList& releaseIds, const ResetTarget& target);
QJsonObject saveConfigFile(const QString& file, const QString& content, const std::optional<QString>& cwd = {},
    const std::optional<QString>& expectedRevision = {}, const QStringList& releaseIds = {});
QJsonObject createConfigFile(const std::optional<QString>& label,
                             bool cloneCurrent,
                             const std::optional<QString>& content = {},
                             const std::optional<QString>& cwd = {},
                             const std::optional<QString>& file = {},
                             const std::optional<ConfigSubscriptionInput>& subscription = {});
QJsonObject selectConfigFile(const QString& file, const std::optional<QString>& cwd = {});
QJsonObject deleteConfigFile(const QString& file, const std::optional<QString>& cwd = {},
    const std::optional<QString>& expectedRevision = {});
QJsonObject setConfigSubscription(const QString& file,
                                  const std::optional<ConfigSubscriptionInput>& subscription,
                                  const std::optional<QString>& cwd = {},
    const std::optional<QString>& expectedRevision = {});
QJsonObject refreshConfigSubscription(const QString& file, const std::optional<QString>& cwd = {});
QJsonObject listBinaries(const QString& query, const std::optional<int>& limit = {});
QJsonObject completeShell(const QString& cwd,
                          const QString& line,
                          const std::optional<int>& cursor = {},
                          const std::optional<int>& limit = {});
// A page of messages ending right before message `before`.
QJsonObject messages(const QString& sessionId, const QString& before, int limit);
// A range of messages in [startSeq, endSeq).
QJsonObject messagesRange(const QString& sessionId, quint64 startSeq, quint64 endSeq, std::optional<int> limit = {});
// The bytes of an image the messages only name.
QJsonObject getImage(const QString& sessionId, const QString& imageId);
// A goal file bound by a successful `create_session` / `resume_session` call, read fresh from disk.
QJsonObject getGoalFile(const QString& sessionId, const QString& messageId, const QString& callId, const QString& path);
QJsonObject retryNow(const QString& sessionId);
QJsonObject runToolNow(const QString& sessionId, const QString& callId = {});
QJsonObject listGroups();
QJsonObject stashAll(const std::optional<QString>& name = {});
QJsonObject createGroup(const std::optional<QString>& name, const QStringList& sessionIds, bool stashLive);
QJsonObject renameGroup(const QString& groupId, const QString& name);
QJsonObject setGroupLocked(const QString& groupId, bool locked);
QJsonObject deleteGroup(const QString& groupId);
QJsonObject addToGroup(const QString& groupId, const QString& sessionId, const std::optional<quint32>& position = {}, bool stashLive = true);
QJsonObject moveGroupMember(const std::optional<QString>& fromGroupId,
                            const QString& toGroupId,
                            const QString& sessionId,
                            quint32 position,
                            bool stashLive = true);
QJsonObject removeFromGroup(const QString& groupId, const QString& sessionId);
QJsonObject mergeGroups(const QString& sourceGroupId, const QString& targetGroupId);
QJsonObject restoreGroup(const QString& groupId);
QJsonObject restoreGroupMember(const QString& groupId, const QString& sessionId);
QJsonObject answerRestore(bool accept);
QJsonObject getUpdateStatus();
QJsonObject checkUpdate(bool force = false, std::optional<bool> includePrerelease = std::nullopt);
QJsonObject listReleases(std::optional<int> page = 1,
                         std::optional<int> perPage = 10,
                         std::optional<bool> includePrerelease = std::nullopt,
                         std::optional<bool> summaryOnly = std::nullopt);
QJsonObject getReleaseNotes(const QString& tag);
QJsonObject applyUpdate(const QString& tag = {}, std::optional<bool> includePrerelease = std::nullopt);
QJsonObject ackUpdated();
QJsonObject shutdown();
QJsonObject ping();

} // namespace refgui::proto::request
