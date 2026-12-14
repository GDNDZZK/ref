#pragma once

#include <QObject>
#include <QPointer>
#include <QQmlParserStatus>
#include <QQuickTextDocument>
#include <QString>
#include <QTextDocument>
#include <QVariantList>
#include <QVariantMap>
#include <QtQmlIntegration>
#include <QtTypes>

class LineViewDocument : public QObject, public QQmlParserStatus
{
	Q_OBJECT
	Q_INTERFACES(QQmlParserStatus)
	QML_ELEMENT
	Q_PROPERTY(QQuickTextDocument* document READ document WRITE setDocument NOTIFY documentChanged FINAL)
	Q_PROPERTY(QVariantList rows READ rows WRITE setRows NOTIFY rowsChanged FINAL)
	Q_PROPERTY(QString filePath READ filePath WRITE setFilePath NOTIFY filePathChanged FINAL)
	Q_PROPERTY(Mode mode READ mode WRITE setMode NOTIFY modeChanged FINAL)
	Q_PROPERTY(bool dark READ dark WRITE setDark NOTIFY darkChanged FINAL)
	Q_PROPERTY(QVariantMap styles READ styles WRITE setStyles NOTIFY stylesChanged FINAL)
	Q_PROPERTY(int rowHeight READ rowHeight WRITE setRowHeight NOTIFY rowHeightChanged FINAL)
	Q_PROPERTY(qreal signIndent READ signIndent WRITE setSignIndent NOTIFY signIndentChanged FINAL)

public:
	enum class Mode
	{
		Plain,
		Source,
		Diff,
	};
	Q_ENUM(Mode)

	explicit LineViewDocument(QObject* parent = nullptr);

	void classBegin() override {}
	void componentComplete() override;

	QQuickTextDocument* document() const { return m_document; }
	void setDocument(QQuickTextDocument* document);

	QVariantList rows() const { return m_rows; }
	void setRows(const QVariantList& rows);

	QString filePath() const { return m_filePath; }
	void setFilePath(const QString& filePath);

	Mode mode() const { return m_mode; }
	void setMode(Mode mode);

	bool dark() const { return m_dark; }
	void setDark(bool dark);

	QVariantMap styles() const { return m_styles; }
	void setStyles(const QVariantMap& styles);

	int rowHeight() const { return m_rowHeight; }
	void setRowHeight(int rowHeight);

	qreal signIndent() const { return m_signIndent; }
	void setSignIndent(qreal signIndent);

signals:
	void documentChanged();
	void rowsChanged();
	void filePathChanged();
	void modeChanged();
	void darkChanged();
	void stylesChanged();
	void rowHeightChanged();
	void signIndentChanged();

private:
	void rebuild();

	QPointer<QQuickTextDocument> m_document;
	QPointer<QTextDocument> m_textDocument;
	QVariantList m_rows;
	QString m_filePath;
	Mode m_mode = Mode::Plain;
	bool m_dark = false;
	QVariantMap m_styles;
	int m_rowHeight = 18;
	qreal m_signIndent = 0.0;
	bool m_completed = false;
};
