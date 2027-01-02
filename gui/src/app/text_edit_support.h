#pragma once

#include <QObject>
#include <QQuickTextDocument>
#include <QTextDocument>
#include <QtQmlIntegration>

// Disables QTextDocument's built-in undo/redo stack so ComposerModel owns all undo history.
class TextEditSupport : public QObject
{
	Q_OBJECT
	QML_ELEMENT
	QML_SINGLETON
	Q_PROPERTY(int maxHighlightChars READ maxHighlightChars CONSTANT)

public:
	int maxHighlightChars() const;
	Q_INVOKABLE QString formatConfigForEditing(const QString& rawText) const;
	Q_INVOKABLE QString mergeConfigEdit(const QString& previousRaw, const QString& nextDisplay) const;
	Q_INVOKABLE void clearUndoHistory(QQuickTextDocument* document) const
	{
		if(document && document->textDocument())
		{
			document->textDocument()->clearUndoRedoStacks();
		}
	}

	Q_INVOKABLE void disableUndoRedo(QQuickTextDocument* document) const
	{
		if(document && document->textDocument())
		{
			document->textDocument()->setUndoRedoEnabled(false);
		}
	}
};
