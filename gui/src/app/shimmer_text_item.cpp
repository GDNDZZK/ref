#include "shimmer_text_item.h"

#include <QFontMetricsF>
#include <QLinearGradient>
#include <QPainter>
#include <QPen>
#include <QPointF>
#include <QtMath>

#include <algorithm>
#include <cmath>

namespace
{

constexpr qreal SweepAngleDeg = 18.0;
constexpr qreal MinSweepSpan = 72.0;
constexpr qreal SpanWidthRatio = 1.4;
constexpr qreal MidStopRatio = 0.28;
constexpr qreal MidColorWeight = 0.3;
constexpr qreal FallbackBaselineRatio = 0.8;

QColor mixColor(const QColor& a, const QColor& b, qreal t)
{
	return QColor::fromRgbF(
		static_cast<float>(a.redF() + (b.redF() - a.redF()) * t),
		static_cast<float>(a.greenF() + (b.greenF() - a.greenF()) * t),
		static_cast<float>(a.blueF() + (b.blueF() - a.blueF()) * t),
		static_cast<float>(a.alphaF() + (b.alphaF() - a.alphaF()) * t));
}

} // namespace

ShimmerTextItem::ShimmerTextItem(QQuickItem* parent)
	: QQuickPaintedItem(parent)
{
	setOpaquePainting(false);
	setAntialiasing(true);
	setMipmap(false);
}

void ShimmerTextItem::setText(const QString& text)
{
	if(m_text == text)
	{
		return;
	}
	m_text = text;
	emit textChanged();
	update();
}

void ShimmerTextItem::setFont(const QFont& font)
{
	if(m_font == font)
	{
		return;
	}
	m_font = font;
	emit fontChanged();
	update();
}

void ShimmerTextItem::setColor(const QColor& color)
{
	if(m_color == color)
	{
		return;
	}
	m_color = color;
	emit colorChanged();
	update();
}

void ShimmerTextItem::setHighlight(const QColor& highlight)
{
	if(m_highlight == highlight)
	{
		return;
	}
	m_highlight = highlight;
	emit highlightChanged();
	update();
}

void ShimmerTextItem::setPhase(qreal phase)
{
	const qreal sanitized = std::isfinite(phase) ? phase : 0.0;
	if(qFuzzyCompare(m_phase + 1.0, sanitized + 1.0))
	{
		return;
	}
	m_phase = sanitized;
	emit phaseChanged();
	update();
}

void ShimmerTextItem::paint(QPainter* painter)
{
	if(painter == nullptr || m_text.isEmpty() || width() <= 0.0 || height() <= 0.0)
	{
		return;
	}

	const qreal w = width();
	const qreal h = height();
	const qreal span = std::max(w * SpanWidthRatio, MinSweepSpan);
	const qreal travel = w + span;
	const qreal cx = -span * 0.5 + m_phase * travel;
	const qreal cy = h * 0.5;
	const qreal rad = qDegreesToRadians(SweepAngleDeg);
	const qreal dx = std::cos(rad) * (span * 0.5);
	const qreal dy = std::sin(rad) * (span * 0.5);

	const QColor midColor = mixColor(m_color, m_highlight, MidColorWeight);
	QLinearGradient grad(cx - dx, cy - dy, cx + dx, cy + dy);
	grad.setColorAt(0.0, m_color);
	grad.setColorAt(MidStopRatio, midColor);
	grad.setColorAt(0.5, m_highlight);
	grad.setColorAt(1.0 - MidStopRatio, midColor);
	grad.setColorAt(1.0, m_color);

	painter->save();
	painter->setRenderHint(QPainter::Antialiasing, true);
	painter->setRenderHint(QPainter::TextAntialiasing, true);
	painter->setFont(m_font);
	QPen pen;
	pen.setBrush(grad);
	painter->setPen(pen);

	const QFontMetricsF metrics(m_font);
	const qreal ascent = metrics.ascent();
	const qreal baselineY = ascent > 0.0 ? ascent : h * FallbackBaselineRatio;
	painter->drawText(QPointF(0.0, baselineY), m_text);
	painter->restore();
}
