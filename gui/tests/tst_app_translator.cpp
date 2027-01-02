#include "app/app_translator.h"
#include "workspace/settings.h"

#include <QDate>
#include <QDateTime>
#include <QLocale>
#include <QQmlEngine>
#include <QTime>
#include <QTranslator>
#include <QtTest>

using namespace Qt::StringLiterals;
using refgui::workspace::Settings;

namespace
{

// The chip of a grep result, as GrepBody builds it: the matches in the sentence, the files as its argument.
QString grepChip(int matches, int files)
{
	return QCoreApplication::translate("GrepBody", "%n match(es) in %1", "", matches)
	    .arg(QCoreApplication::translate("GrepBody", "%n file(s)", "", files));
}

QString moreLines(int lines)
{
	return QCoreApplication::translate("LineView", "Show %n more line(s)", "", lines);
}

// The title of the restore card, and its toast about sessions that stayed lost.
QString restoreQuestion(int sessions)
{
	return QCoreApplication::translate("RestoreCard", "Restore %n session(s) from last time?", "", sessions);
}

QString restoreFailures(int sessions)
{
	return QCoreApplication::translate("Workspace", "%n session(s) could not be restored: %1", "", sessions)
	    .arg(u"fix-ci: Directory does not exist: /x"_s);
}

} // namespace

class TestAppTranslator : public QObject
{
	Q_OBJECT

private slots:
	void initTestCase()
	{
		m_initialLocale = QLocale();
	}

	void cleanup()
	{
		QLocale::setDefault(m_initialLocale);
	}

	void englishHasItsPluralForms()
	{
		AppTranslator translator;
		translator.setLanguage(Settings::English);

		QCOMPARE(moreLines(1), u"Show 1 more line"_s);
		QCOMPARE(moreLines(2), u"Show 2 more lines"_s);
		QCOMPARE(grepChip(1, 1), u"1 match in 1 file"_s);
		QCOMPARE(grepChip(2, 1), u"2 matches in 1 file"_s);
		QCOMPARE(grepChip(1, 3), u"1 match in 3 files"_s);
		QCOMPARE(QCoreApplication::translate("FindBody", "%n result(s)", "", 0), u"0 results"_s);
		QCOMPARE(QCoreApplication::translate("BashBody", "%n earlier line(s)", "", 1), u"1 earlier line"_s);
		QCOMPARE(restoreQuestion(1), u"Restore 1 session from last time?"_s);
		QCOMPARE(restoreQuestion(2), u"Restore 2 sessions from last time?"_s);
		QCOMPARE(restoreFailures(1), u"1 session could not be restored: fix-ci: Directory does not exist: /x"_s);
		QCOMPARE(restoreFailures(2), u"2 sessions could not be restored: fix-ci: Directory does not exist: /x"_s);
	}

	void aLanguageWithoutAFileShowsEnglishPlurals()
	{
		AppTranslator translator;
		translator.setLanguage(u"de_DE"_s);

		QCOMPARE(grepChip(2, 2), u"2 matches in 2 files"_s);
	}

	void theSystemLanguageDecides()
	{
		AppTranslator translator;
		translator.setLanguage(u"zh_CN"_s);
		QCOMPARE(QLocale().language(), QLocale::Chinese);

		translator.setLanguage(Settings::System);
		QTranslator probe;
		const bool systemLoaded = probe.load(QLocale::system(), u"ref-gui"_s, u"_"_s, u":/i18n"_s);
		const QString expected = systemLoaded
			? probe.translate("LineView", "Show %n more line(s)", "", 1).replace(u"%n"_s, u"1"_s)
			: u"Show 1 more line"_s;
		QCOMPARE(moreLines(1), expected);
		if(systemLoaded && QLocale::system().language() == QLocale::Chinese)
		{
			QCOMPARE(QLocale(), QLocale::system());
		}
		else if(!systemLoaded)
		{
			QCOMPARE(QLocale(), QLocale(QLocale::English));
		}
	}

	void chineseKeepsItsWordOrder()
	{
		AppTranslator translator;
		translator.setLanguage(u"zh_CN"_s);

		QCOMPARE(grepChip(1, 1), u"1 个文件中有 1 处匹配"_s);
		QCOMPARE(grepChip(5, 2), u"2 个文件中有 5 处匹配"_s);
		QCOMPARE(moreLines(3), u"再显示 3 行"_s);
		QCOMPARE(restoreQuestion(2), u"恢复上次的 2 个会话？"_s);
		QCOMPARE(QCoreApplication::translate("RestoreCard", "Interrupted"), u"被中断"_s);
		QCOMPARE(QCoreApplication::translate("RestoreCard", "Idle"), u"空闲"_s);
		QCOMPARE(restoreFailures(2), u"2 个会话未能恢复：fix-ci: Directory does not exist: /x"_s);
		QCOMPARE(QCoreApplication::translate("ConfigDialog", "Providers & Models"), u"提供商与模型"_s);
		QCOMPARE(QCoreApplication::translate("Commands", "Reload configuration"), u"重新加载配置"_s);
		QCOMPARE(QCoreApplication::translate("refgui::composer::ComposerModel", "Unknown command /%1 — did you mean /%2?")
		             .arg(u"modl"_s, u"models"_s),
		         u"未知命令 /modl — 你是指 /models 吗？"_s);
		QCOMPARE(QCoreApplication::translate("Workspace", "Unknown model \"%1\".").arg(u"foo"_s), u"未知模型“foo”。"_s);
		QCOMPARE(QCoreApplication::translate("ConfigDialog", "Unsaved — save to apply."), u"未保存，保存后生效。"_s);
		QCOMPARE(QCoreApplication::translate("refgui::workspace::ConfigEditorController", "No changes to save."), u"没有可写入的更改。"_s);
		QCOMPARE(QCoreApplication::translate("refgui::workspace::ConfigEditorController", "Saved %1 — click Reload to apply").arg(u"ref.json"_s),
		         u"已保存 ref.json — 点击“重新加载”生效"_s);
		QCOMPARE(QCoreApplication::translate("CodeCard", "Light background"), u"浅底"_s);
		QCOMPARE(QCoreApplication::translate("CodeCard", "Dark background"), u"深底"_s);
		QCOMPARE(QCoreApplication::translate("CodeCard", "SVG preview unavailable"), u"无法预览 SVG"_s);
		QCOMPARE(QCoreApplication::translate("MessagePositionButton", "Top"), u"到顶"_s);
		QCOMPARE(QCoreApplication::translate("MessagePositionButton", "Bottom"), u"到底"_s);
		QCOMPARE(QCoreApplication::translate("MessagePositionButton", "Go"), u"跳转"_s);
		QCOMPARE(QCoreApplication::translate("Format", "MMM d"), u"M月d日"_s);
		QCOMPARE(QCoreApplication::translate("Format", "MMM d, yyyy"), u"yyyy年M月d日"_s);
		QCOMPARE(QCoreApplication::translate("BashBody", "no timeout"), u"无超时限制"_s);
		QCOMPARE(QCoreApplication::translate("BashBody", "timeout %1s").arg(120), u"超时 120 秒"_s);
		QCOMPARE(QCoreApplication::translate("BashBody", "cwd %1").arg(u"/tmp"_s), u"工作目录 /tmp"_s);
		QCOMPARE(QCoreApplication::translate("GrepBody", "path"), u"路径"_s);
		QCOMPARE(QCoreApplication::translate("GrepBody", "files"), u"文件"_s);
		QCOMPARE(QCoreApplication::translate("GrepBody", "literal"), u"纯文本"_s);
		QCOMPARE(QCoreApplication::translate("GrepBody", "ignore case"), u"忽略大小写"_s);
		QCOMPARE(QCoreApplication::translate("GrepBody", "context"), u"上下文"_s);
		QCOMPARE(QCoreApplication::translate("GrepBody", "limit"), u"上限"_s);
		QCOMPARE(QCoreApplication::translate("FindBody", "path"), u"路径"_s);
		QCOMPARE(QCoreApplication::translate("FindBody", "type"), u"类型"_s);
		QCOMPARE(QCoreApplication::translate("FindBody", "files only"), u"仅文件"_s);
		QCOMPARE(QCoreApplication::translate("FindBody", "dirs only"), u"仅目录"_s);
		QCOMPARE(QCoreApplication::translate("FindBody", "any"), u"全部"_s);
		QCOMPARE(QCoreApplication::translate("FindBody", "limit"), u"上限"_s);
		QCOMPARE(QCoreApplication::translate("AgentsDialog", "Default agent with full tool access."),
		         u"默认智能体，拥有完整工具权限。"_s);
		QCOMPARE(QCoreApplication::translate("AgentsDialog", "Analysis and planning; can only create or edit Markdown (.md) files."),
		         u"分析与规划；仅可创建或编辑 Markdown（.md）文件。"_s);
		QCOMPARE(QCoreApplication::translate("AgentsDialog", "General-purpose agent for multi-step tasks; runs in its own session."),
		         u"适用于多步骤任务的通用智能体，在独立会话中运行。"_s);
		QCOMPARE(QCoreApplication::translate("AgentsDialog", "Fast read-only agent for finding files, searching code, and answering codebase questions."),
		         u"快速只读智能体，用于查找文件、搜索代码和解答代码库问题。"_s);
		QCOMPARE(QCoreApplication::translate("AgentsDialog", "Configures and updates ref itself: manages ref.json, profiles.json & remote subscriptions, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates."),
		         u"配置与更新 ref 自身：管理 ref.json、profiles.json 与远程订阅、技能、MCP 服务器、供应商、权限、延迟、自定义智能体、命令、发布说明和自更新。"_s);
		QCOMPARE(QCoreApplication::translate("AgentsDialog", "Summarizes the conversation when the context is compacted (/compact, automatic)."),
		         u"在上下文压缩（/compact 或自动压缩）时总结对话内容。"_s);
	}

	void changingTheLanguageTakesEffectAtOnce()
	{
		AppTranslator translator;
		translator.setLanguage(u"zh_CN"_s);
		translator.setLanguage(Settings::English);

		QCOMPARE(moreLines(2), u"Show 2 more lines"_s);
	}

	void relativeTimeFormatsDatesAccordingToLanguage()
	{
		AppTranslator translator;
		QQmlEngine engine;
		QObject* format = engine.singletonInstance<QObject*>(u"RefGuiFormatTest"_s, u"Format"_s);
		QVERIFY(format != nullptr);

		const auto formatRelativeTime = [format](const QDate& date) -> QString {
			const qint64 ms = QDateTime(date, QTime(12, 0)).toMSecsSinceEpoch();
			QVariant result;
			const bool ok = QMetaObject::invokeMethod(format, "relativeTime", Q_RETURN_ARG(QVariant, result), Q_ARG(QVariant, static_cast<double>(ms)));
			return ok ? result.toString() : QString();
		};

		const QDate today = QDate::currentDate();
		const QDate lastYearNov27(today.year() - 1, 11, 27);
		const QDate nov27ThisYear(today.year(), 11, 27);
		const QDate sameYearPast = today >= QDate(today.year(), 11, 29) ? nov27ThisYear : today.addDays(-3);

		translator.setLanguage(Settings::English);
		QCOMPARE(formatRelativeTime(lastYearNov27),
		         QLocale(QLocale::English).toString(lastYearNov27, u"MMM d, yyyy"_s));
		if(sameYearPast.year() == today.year())
		{
			QCOMPARE(formatRelativeTime(sameYearPast),
			         QLocale(QLocale::English).toString(sameYearPast, u"MMM d"_s));
			if(sameYearPast == nov27ThisYear)
			{
				QCOMPARE(formatRelativeTime(nov27ThisYear), u"Nov 27"_s);
			}
		}

		translator.setLanguage(u"zh_CN"_s);
		QCOMPARE(formatRelativeTime(lastYearNov27),
		         QLocale(u"zh_CN"_s).toString(lastYearNov27, u"yyyy年M月d日"_s));
		if(sameYearPast.year() == today.year())
		{
			QCOMPARE(formatRelativeTime(sameYearPast),
			         QLocale(u"zh_CN"_s).toString(sameYearPast, u"M月d日"_s));
			if(sameYearPast == nov27ThisYear)
			{
				QCOMPARE(formatRelativeTime(nov27ThisYear), u"11月27日"_s);
			}
		}
	}

private:
	QLocale m_initialLocale;
};

QTEST_MAIN(TestAppTranslator)
#include "tst_app_translator.moc"
