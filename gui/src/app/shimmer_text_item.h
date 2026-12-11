#pragma once

#include <QColor>
#include <QFont>
#include <QQuickPaintedItem>
#include <QString>
#include <QtQmlIntegration>

class QPainter;

// Paints single-line text with an angled multi-stop highlight sweep across the glyphs.
class ShimmerTextItem : public QQuickPaintedItem
{
	Q_OBJECT
	QML_ELEMENT
	Q_PROPERTY(QString text READ text WRITE setText NOTIFY textChanged FINAL)
	Q_PROPERTY(QFont font READ font WRITE setFont NOTIFY fontChanged FINAL)
	Q_PROPERTY(QColor color READ color WRITE setColor NOTIFY colorChanged FINAL)
	Q_PROPERTY(QColor highlight READ highlight WRITE setHighlight NOTIFY highlightChanged FINAL)
	Q_PROPERTY(qreal phase READ phase WRITE setPhase NOTIFY phaseChanged FINAL)

public:
	explicit ShimmerTextItem(QQuickItem* parent = nullptr);

	QString text() const
	{
		return m_text;
	}
	void setText(const QString& text);

	QFont font() const
	{
		return m_font;
	}
	void setFont(const QFont& font);

	QColor color() const
	{
		return m_color;
	}
	void setColor(const QColor& color);

	QColor highlight() const
	{
		return m_highlight;
	}
	void setHighlight(const QColor& highlight);

	qreal phase() const
	{
		return m_phase;
	}
	void setPhase(qreal phase);

	void paint(QPainter* painter) override;

signals:
	void textChanged();
	void fontChanged();
	void colorChanged();
	void highlightChanged();
	void phaseChanged();

private:
	QString m_text;
	QFont m_font;
	QColor m_color;
	QColor m_highlight;
	qreal m_phase = 0.0;
};
