#pragma once

#include "client/backend.h"
#include "workspace/backend_config.h"
#include "workspace/config_json_patcher.h"
#include "workspace/connection.h"

#include <QCoroTask>
#include <QMap>
#include <QObject>
#include <QString>
#include <QStringList>
#include <QVariant>
#include <QVariantList>
#include <QVariantMap>

#include <optional>

namespace refgui::workspace
{

// State and backend operations for ConfigDialog (`profiles.json` profiles and remote subscriptions):
// lossless Visual <-> JSONC sync via ConfigJsonPatcher, dirty tracking, and profile CRUD.
class ConfigEditorController : public QObject
{
	Q_OBJECT
	Q_PROPERTY(bool loading READ isLoading NOTIFY busyStateChanged)
	Q_PROPERTY(bool saving READ isSaving NOTIFY busyStateChanged)
	Q_PROPERTY(bool busy READ isBusy NOTIFY busyStateChanged)
	Q_PROPERTY(QVariantMap resetReview READ resetReview NOTIFY busyStateChanged)
	Q_PROPERTY(QString errorText READ errorText NOTIFY errorTextChanged)
	Q_PROPERTY(QString configDir READ configDir NOTIFY filesChanged)
	Q_PROPERTY(QVariantList files READ files NOTIFY filesChanged)
	Q_PROPERTY(QString selectedFile READ selectedFile NOTIFY filesChanged)
	Q_PROPERTY(bool selectedFileActive READ isSelectedFileActive NOTIFY filesChanged)
	Q_PROPERTY(bool selectedFileExists READ selectedFileExists NOTIFY filesChanged)
	Q_PROPERTY(bool selectedFileExternal READ isSelectedFileExternal NOTIFY filesChanged)
	Q_PROPERTY(bool selectedFileSubscribed READ isSelectedFileSubscribed NOTIFY filesChanged)
	Q_PROPERTY(QVariantMap selectedSubscription READ selectedSubscription NOTIFY filesChanged)
	Q_PROPERTY(QVariantList subscriptionChanges READ subscriptionChanges NOTIFY draftEditsChanged)
	Q_PROPERTY(QString editStatus READ editStatus NOTIFY draftEditsChanged)
	Q_PROPERTY(quint64 draftSerial READ draftSerial NOTIFY draftEditsChanged)
	Q_PROPERTY(bool canUndoReset READ canUndoReset NOTIFY draftEditsChanged)
	Q_PROPERTY(bool canRedoReset READ canRedoReset NOTIFY draftEditsChanged)
	Q_PROPERTY(bool canEdit READ canEdit NOTIFY draftEditsChanged)
	Q_PROPERTY(bool writable READ writable NOTIFY draftEditsChanged)
	Q_PROPERTY(bool hasJsoncOverride READ hasJsoncOverride NOTIFY filesChanged)
	Q_PROPERTY(QString envConfigOverride READ envConfigOverride NOTIFY filesChanged)
	Q_PROPERTY(QStringList projectOverrides READ projectOverrides NOTIFY filesChanged)
	Q_PROPERTY(QStringList warnings READ warnings NOTIFY filesChanged)
	Q_PROPERTY(QVariantMap envStatus READ envStatus NOTIFY envStatusChanged)
	Q_PROPERTY(QString mode READ mode NOTIFY modeChanged)
	Q_PROPERTY(QString rawText READ rawText NOTIFY rawTextChanged)
	Q_PROPERTY(QVariantMap parsed READ parsed NOTIFY parsedChanged)
	Q_PROPERTY(QString parseError READ parseError NOTIFY parseErrorChanged)
	Q_PROPERTY(bool dirty READ isDirty NOTIFY dirtyChanged)
	Q_PROPERTY(int revision READ revision NOTIFY parsedChanged)

public:
	ConfigEditorController(Connection& connection, BackendConfig& backendConfig, QObject* parent = nullptr);

	bool isLoading() const { return m_loading; }
	bool isSaving() const { return m_saving; }
	bool isBusy() const { return m_loading || m_saving || m_resetReview.has_value(); }
	const QString& errorText() const { return m_errorText; }
	const QString& configDir() const { return m_configDir; }
	QVariantList files() const { return m_files; }
	const QString& selectedFile() const { return m_selectedFile; }
	bool isSelectedFileActive() const { return m_selectedFileActive; }
	bool selectedFileExists() const { return m_selectedFileExists; }
	bool isSelectedFileExternal() const { return m_selectedFileExternal; }
	bool isSelectedFileSubscribed() const { return m_selectedFileSubscribed; }
	QVariantMap selectedSubscription() const { return m_selectedSubscription; }
	bool hasJsoncOverride() const { return m_hasJsoncOverride; }
	const QString& envConfigOverride() const { return m_envConfigOverride; }
	const QStringList& projectOverrides() const { return m_projectOverrides; }
	const QStringList& warnings() const { return m_warnings; }
	QVariantMap envStatus() const { return m_envStatus; }
	const QString& mode() const { return m_mode; }
	const QString& rawText() const { return m_rawText; }
	QVariantMap parsed() const { return m_patcher.orderedRoot().toVariantMap(); }
	const QString& parseError() const { return m_parseError; }
	bool isDirty() const { return m_dirty; }
	int revision() const { return m_revision; }

	QVariantList subscriptionChanges() const;
	QVariantMap resetReview() const;
	Q_INVOKABLE void resolveResetReview(const QString& ticket, bool accept);
	QString editStatus() const;
	quint64 draftSerial() const { return m_draftSerial; }
	bool canUndoReset() const { return !m_undo.isEmpty(); }
	bool canRedoReset() const { return !m_redo.isEmpty(); }
	bool writable() const;
	bool canEdit() const;
	Q_INVOKABLE QVariantMap resetGroup(const QStringList& path) const;
	Q_INVOKABLE QVariantMap resetTarget(const QVariantList& paths) const;
	Q_INVOKABLE void resetOverrides(const QVariantMap& target, bool all);
	Q_INVOKABLE void setDraftSelection(int start, int end);
	Q_INVOKABLE void undoReset(bool redo);
	Q_INVOKABLE void clearResetHistory();

	const ConfigJsonPatcher& patcher() const { return m_patcher; }

	// Opens the editor for `cwd` (uses BackendConfig::cwd when empty) and loads the active profile.
	Q_INVOKABLE void open(const QString& targetCwd = {});
	// Loads a specific profile (`"ref.json"` or `"ref.json.<n>.bak"`) without swapping it into active.
	Q_INVOKABLE void loadFile(const QString& fileName);
	// Saves the currently selected profile via atomic copy-on-write on the backend (click Reload to apply).
	Q_INVOKABLE void save();
	// Reverts unsaved Visual / JSON edits back to the last loaded or saved state.
	Q_INVOKABLE void discard();
	// Clears all editor state and cancels pending fetches (e.g. on backend switch).
	void reset();
	// Creates a new local profile (`file` optional, e.g. `"work.json"`).
	Q_INVOKABLE void createProfile(const QString& label, bool cloneCurrent, const QString& file = {});
	// Creates a new profile subscribed to a remote HTTP/HTTPS JSON/JSONC URL.
	Q_INVOKABLE void createSubscriptionProfile(const QString& url,
	                                             const QString& name,
	                                             const QString& file,
	                                             bool autoUpdate,
	                                             int intervalMinutes,
	                                             bool updateOnStartup);
	// Attaches or updates the remote subscription for `file`.
	Q_INVOKABLE void saveSubscription(const QString& file,
	                                  const QString& url,
	                                  const QString& name,
	                                  bool autoUpdate,
	                                  int intervalMinutes,
	                                  bool updateOnStartup);
	// Removes the remote subscription link for `file` while keeping the local file.
	Q_INVOKABLE void unlinkSubscription(const QString& file);
	// Immediately fetches and refreshes the remote subscription for `file`.
	Q_INVOKABLE void refreshSubscription(const QString& file);
	// Activates `fileName` in `profiles.json` (click Reload to apply).
	Q_INVOKABLE void activateProfile(const QString& fileName);
	// Deletes `fileName` (or removes external reference from `profiles.json`; click Reload to apply if active).
	Q_INVOKABLE void deleteProfile(const QString& fileName);
	// Active profile: reloads runtime config and re-reads file. Inactive subscribed: refreshes remote URL. Inactive local: re-reads file.
	Q_INVOKABLE void reloadFromDisk();

	// Switches between `"visual"` and `"json"`. Returns false when `"json" -> "visual"` is blocked
	// by a JSONC syntax error (leaving `parseError` populated).
	Q_INVOKABLE bool setMode(const QString& targetMode);
	// Updates the raw JSONC text in `"json"` mode and validates syntax live.
	Q_INVOKABLE void setRawText(const QString& newText);
	Q_INVOKABLE bool safeVisualValue(const QString& raw) const;

	// Lossless ConfigJsonPatcher operations for Visual mode.
	Q_INVOKABLE QVariant valueAt(const QStringList& path) const;
	Q_INVOKABLE bool boolAt(const QStringList& path, bool fallback = false) const;
	Q_INVOKABLE bool contains(const QStringList& path) const;
	Q_INVOKABLE QStringList keysAt(const QStringList& path) const;
	Q_INVOKABLE QVariantList orderedEntriesAt(const QStringList& path) const;
	Q_INVOKABLE void setOrderedObjectAt(const QStringList& path, const QVariantList& entries, bool removeWhenEmpty = true, bool pruneEmptyAncestors = false);
	Q_INVOKABLE QVariant permissionAt(const QStringList& path) const;
	Q_INVOKABLE void setPermissionAt(const QStringList& path, const QVariant& permission, bool pruneEmptyAncestors = true);
	Q_INVOKABLE void setValueAt(const QStringList& path, const QVariant& value);
	Q_INVOKABLE void setStringAt(const QStringList& path, const QString& text, bool removeWhenEmpty = true);
	Q_INVOKABLE void setStringListAt(const QStringList& path, const QStringList& list, bool removeWhenEmpty = true);
	// Parses `jsonText` as JSON/JSONC and writes it at `path` (empty `jsonText` removes `path`).
	// Returns an error string on invalid JSON, or empty string on success.
	Q_INVOKABLE QString setSerializedJsonAt(const QStringList& path, const QString& jsonText, bool removeWhenEmptyObject = false);
	Q_INVOKABLE QString formatJsonAt(const QStringList& path) const;
	Q_INVOKABLE void removeAt(const QStringList& path, bool pruneEmptyAncestors = true);
	Q_INVOKABLE bool renameKeyAt(const QStringList& parentPath, const QString& oldKey, const QString& newKey);

	// Adds a provider entry from a preset (`"anthropic"`, `"openai"`, `"deepseek"`, `"openrouter"`,
	// `"ollama"`, or `"custom"`), returning the created provider key (or empty on conflict).
	Q_INVOKABLE QString addProviderPreset(const QString& presetId, const QString& customKey = {});

	// Combined `{label, value, description}` options from both the edited JSON and live BackendConfig.
	Q_INVOKABLE QVariantList modelOptions() const;
	Q_INVOKABLE QVariantList agentOptions() const;
	Q_INVOKABLE QVariantList variantOptions(const QString& modelRef) const;

signals:
	void busyStateChanged();
	void errorTextChanged();
	void filesChanged();
	void envStatusChanged();
	void modeChanged();
	void rawTextChanged();
	void parsedChanged();
	void parseErrorChanged();
	void dirtyChanged();
	void saved();
	void saveFailed();
	void draftEditsChanged();
	void overrideResetRequested(const QVariantMap& target);
	void draftReplaced(int start, int end);
	void toastRequested(const QString& level, const QString& text);

private:
	// A preview is a new comparison point for local markers, never a new disk baseline.
	// Anchors and origins contain only comparisonRoot values, never the editable tree.
	using DraftOrigins = QMap<QStringList, OrderedJsonValue>;
	struct DraftState
	{
		QString rawText;
		QStringList releaseIds;
		std::optional<OrderedJsonObject> anchor;
		QList<proto::ConfigChange> changes;
		DraftOrigins origins;
		QString mode;
		int start = 0;
		int end = 0;
	};
	struct ResetStep { DraftState before; DraftState after; };
	struct KnownPaths
	{
		QMap<QString, QStringList> paths;
		QMap<QString, QString> puts;
		void clear()
		{
			paths.clear();
			puts.clear();
		}
		bool operator==(const KnownPaths&) const = default;
	};
	struct ResetCheck
	{
		QStringList extra;
		int hidden = 0;
		KnownPaths next;
		bool operator==(const ResetCheck&) const = default;
	};
	struct ResetReview
	{
		QString ticket;
		QString file;
		QString expected;
		int serial;
		int epoch;
		quint64 version;
		DraftState before;
		proto::ResetTarget target;
		proto::SubscriptionEdits saved;
		KnownPaths known;
		QList<proto::ConfigChange> marks;
		proto::ConfigResetPreview preview;
		ResetCheck check;
	};
	static bool matchesSavedScope(const proto::SubscriptionEdits& prior, const KnownPaths& known,
	                              const QList<proto::ConfigChange>& changes, const OrderedJsonObject& baseline,
	                              const OrderedJsonObject& result, const QStringList& released);
	std::optional<ResetCheck> extraReleases(const ResetReview& review) const;
	bool currentReview(const ResetReview& review) const;
	void adoptReset(ResetReview review);
	void clearReview();
	DraftState draft() const;
	void restoreDraft(const DraftState& state, const OrderedJsonObject& root);
	bool restoreSavedEdits();
	bool clearDraftSteps();
	enum class Installation { Discard, Baseline, Reset, Disconnected };
	struct BeforeInstall
	{
		QString error, parseError, mode;
		bool dirty;
	};
	BeforeInstall beforeInstall() const;
	void notifyInstalled(const BeforeInstall& before, Installation kind, bool busyChanged, bool failed = false);
	void updateChanges(bool branch = true);
	bool visualRoundTripSafe(QStringView raw) const;
	std::optional<QString> expectedRevision() const;
	QString editError(const QString& code) const;
	void reportWriteFailure(const client::Result<proto::ConfigFilesInfo>& result, bool forSave = false);
	QCoro::Task<> previewResetTask(QString file, QString expected, DraftState draft, proto::ResetTarget target);

	std::optional<QString> optionalCwd() const;
	void applyServerInfo(const proto::ConfigFilesInfo& info, bool resetModeOnValid);
	void afterPatcherMutated();
	void updateDirty(bool nextDirty);
	void setErrorText(const QString& message);
	void setParseError(const QString& message);
	void setLoading(bool value);
	void setSaving(bool value);
	QString uniqueKeyUnder(const QStringList& parentPath, const QString& baseName) const;

	QCoro::Task<> fetchTask(std::optional<QString> fileName, bool resetModeOnValid);
	QCoro::Task<> saveTask();
	QCoro::Task<> createTask(std::optional<QString> label,
	                         bool cloneCurrent,
	                         std::optional<QString> file,
	                         std::optional<proto::ConfigSubscriptionInput> subscription);
	QCoro::Task<> setSubscriptionTask(QString fileName, std::optional<proto::ConfigSubscriptionInput> subscription);
	QCoro::Task<> refreshSubscriptionTask(QString fileName);
	QCoro::Task<> activateTask(QString fileName);
	QCoro::Task<> deleteTask(QString fileName, bool wasActive, bool wasExternal);
	QCoro::Task<> reloadTask();

	Connection& m_connection;
	BackendConfig& m_backendConfig;
	QString m_cwd;
	ConfigJsonPatcher m_patcher;
	OrderedJsonObject m_baselineRoot;
	QString m_baselineRawText;
	bool m_hasValidBaseline = true;
	std::optional<proto::SubscriptionEdits> m_edits;
	// Adopted evidence about saved removals constrains this baseline, not an undo step.
	KnownPaths m_knownPaths;
	std::optional<proto::ConfigSubscription> m_savedBinding;
	QStringList m_releaseIds;
	std::optional<OrderedJsonObject> m_anchor;
	QList<proto::ConfigChange> m_anchorChanges;
	DraftOrigins m_origins;
	QList<proto::ConfigChange> m_changes;
	std::optional<ResetReview> m_resetReview;
	QList<ResetStep> m_undo;
	QList<ResetStep> m_redo;
	int m_selectionStart = 0;
	int m_selectionEnd = 0;
	quint64 m_draftSerial = 0;

	enum class SavePhase { None, Preparing, Sent, Finishing };
	SavePhase m_savePhase = SavePhase::None;
	bool m_loading = false;
	bool m_saving = false;
	QString m_errorText;
	QString m_configDir;
	QVariantList m_files;
	QString m_selectedFile{QStringLiteral("ref.json")};
	bool m_selectedFileActive = true;
	bool m_selectedFileExists = false;
	bool m_loaded = false;
	bool m_selectedFileExternal = false;
	bool m_selectedFileSubscribed = false;
	QVariantMap m_selectedSubscription;
	bool m_hasJsoncOverride = false;
	QString m_envConfigOverride;
	QStringList m_projectOverrides;
	QStringList m_warnings;
	QVariantMap m_envStatus;
	QString m_mode{QStringLiteral("visual")};
	QString m_rawText{QStringLiteral("{}\n")};
	QString m_parseError;
	bool m_dirty = false;
	int m_revision = 0;
	int m_fetchSerial = 0;
	int m_mutationEpoch = 0;
};

} // namespace refgui::workspace
