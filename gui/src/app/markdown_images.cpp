#include "app/markdown_document.h"
#include "app/chat_image_provider.h"
#include "app/preview_visibility.h"
#include "session/preview_image.h"

#include <QAbstractTextDocumentLayout>
#include <QQmlEngine>
#include <QQuickAsyncImageProvider>
#include <QQuickWindow>
#include <QTextBlock>
#include <QTextImageFormat>
#include <QTextLayout>
#include <QUuid>

#include <algorithm>
#include <memory>
#include <utility>

using namespace Qt::StringLiterals;

namespace
{

constexpr qreal ThumbnailWidth = 240;
constexpr qreal ThumbnailHeight = 72;

bool intersectsImage(const QTextCursor& cursor, const QRectF& visible)
{
	if(visible.isEmpty())
	{
		return false;
	}
	const QTextBlock block = cursor.document()->findBlock(cursor.selectionStart());
	const QRectF bounds = cursor.document()->documentLayout()->blockBoundingRect(block);
	if(!visible.intersects(bounds))
	{
		return false;
	}
	const QTextLayout* layout = block.layout();
	const int start = cursor.selectionStart() - block.position();
	const int end = cursor.selectionEnd() - block.position();
	for(int i = 0; i < layout->lineCount(); ++i)
	{
		const QTextLine line = layout->lineAt(i);
		if(line.textStart() >= end)
		{
			break;
		}
		const int lineEnd = line.textStart() + line.textLength();
		if(lineEnd <= start)
		{
			continue;
		}
		const qreal x1 = line.cursorToX(std::max(line.textStart(), start));
		const qreal x2 = line.cursorToX(std::min(lineEnd, end));
		const QRectF range(std::min(x1, x2), line.y(), std::abs(x2 - x1), line.height());
		if(visible.intersects(range.translated(bounds.topLeft())))
		{
			return true;
		}
	}
	return false;
}

} // namespace

void MarkdownDocument::setImageContext(const QVariantMap& context)
{
	if(context == m_imageContext)
	{
		return;
	}
	m_imageContext = context;
	scheduleUpdate(PendingUpdate::Incremental);
	emit imageContextChanged();
}

void MarkdownDocument::cancelResponse(const QString& id)
{
	QQuickImageResponse* response = m_responses.take(id);
	disconnect(response, nullptr, this, nullptr);
	response->cancel();
}

void MarkdownDocument::resetImages()
{
	const QStringList keys = m_responses.keys();
	for(const QString& id : keys)
	{
		cancelResponse(id);
	}
	m_images.clear();
}

void MarkdownDocument::prepareImages(refgui::session::ImportResult& result)
{
	const QString mid = m_imageContext.value(u"messageId"_s).toString();
	const int part = m_imageContext.value(u"partIndex"_s).toInt();
	const int cell = m_imageContext.value(u"cell"_s).toInt();
	QVariantList entries;
	for(const auto& anchor : std::as_const(result.inlineImages))
	{
		InlineImageSpan span;
		span.anchor = anchor;
		span.id = refgui::session::previewId(mid, part, anchor);
		// The stable occurrence key is not a clickable link. Each import gets fresh action capabilities.
		const QString alt = anchor.alt.isEmpty() ? tr("Image") : anchor.alt;
		span.picture = refgui::session::previewPicture(m_imageContext, span.id, alt, cell, entries.size());
		span.link = u"preview:"_s + QUuid::createUuid().toString(QUuid::WithoutBraces);
		span.cursor = QTextCursor(m_textDocument);
		span.cursor.setPosition(anchor.start);
		span.cursor.setPosition(anchor.start + anchor.length, QTextCursor::KeepAnchor);
		span.cursor.setKeepPositionOnInsert(true);
		entries.append(span.picture);
		m_images.append(std::move(span));
	}
	// TeX inside alt belongs to the replaced range, not the surrounding prose.
	result.inlineMath.removeIf([&](const auto& math) {
		return std::ranges::any_of(result.inlineImages, [&](const auto& image) {
			return math.start >= image.start && math.start < image.start + image.length;
		});
	});
	m_tailMath = makeMathSpans(result.inlineMath);
	for(auto it = m_images.rbegin(); it != m_images.rend(); ++it)
	{
		writeImage(*it);
	}
	if(!entries.isEmpty())
	{
		emit previewImagesChanged(entries);
	}
}

QString MarkdownDocument::errorLabel(const QString& code) const
{
	if(code == u"preview_permission" || code == u"read_only")
		return tr("Access restricted");
	if(code == u"preview_invalid_image")
		return tr("Unsupported or damaged image");
	if(code == u"preview_limit")
		return tr("Image too large");
	if(code == u"preview_redirect")
		return tr("Redirect blocked");
	if(code == u"preview_busy")
		return tr("Server busy");
	if(code == u"preview_timeout")
		return tr("Timed out");
	return tr("Preview unavailable");
}

void MarkdownDocument::writeImage(InlineImageSpan& span)
{
	span.actions.clear();
	QTextCursor edit(span.cursor);
	edit.setKeepPositionOnInsert(false);
	const int start = edit.selectionStart();
	const QString alt = span.picture.value(u"name"_s).toString();
	edit.beginEditBlock();
	edit.removeSelectedText();
	const auto action = [&](const QString& suffix, const QString& label) {
		const QString link = span.link + suffix;
		span.actions.append(QVariantMap{{u"link"_s, link}, {u"label"_s, label}, {u"offset"_s, edit.position() - start}});
		return link;
	};
	const auto linkText = [&](const QString& suffix, const QString& label, const QString& text) {
		edit.insertText(u" "_s, QTextCharFormat{});
		QTextCharFormat format;
		format.setAnchor(true);
		format.setAnchorHref(action(suffix, label));
		format.setForeground(m_linkColor);
		format.setFontUnderline(true);
		edit.insertText(text, format);
	};
	if(!span.thumbnail.isNull())
	{
		const QString resource = u"inlinepreview:///"_s + span.link.mid(8);
		m_textDocument->addResource(QTextDocument::ImageResource, QUrl(resource), span.thumbnail);
		const QSizeF size = QSizeF(span.thumbnail.size()).scaled(std::min(ThumbnailWidth, m_columnWidth), ThumbnailHeight, Qt::KeepAspectRatio);
		QTextImageFormat format;
		format.setName(resource);
		format.setWidth(std::max<qreal>(1, size.width()));
		format.setHeight(std::max<qreal>(1, size.height()));
		format.setVerticalAlignment(QTextCharFormat::AlignMiddle);
		format.setAnchor(true);
		format.setAnchorHref(action({}, alt));
		format.setProperty(QTextFormat::ImageAltText, alt);
		edit.insertImage(format);
	}
	else
	{
		const QString status = span.error.isEmpty() ? tr("Loading…") : errorLabel(span.error);
		edit.insertText(alt + u" · "_s + status, QTextCharFormat{});
		if(!span.error.isEmpty())
		{
			linkText(u"/retry"_s, tr("Retry"), tr("Retry"));
		}
	}
	linkText(u"/copy"_s, tr("Copy image address"), u"⧉"_s);
	if(refgui::session::isWebImageSource(span.anchor, m_context))
	{
		linkText(u"/source"_s, tr("Open original image"), u"↗"_s);
	}
	if(!span.anchor.outerHref.isEmpty())
	{
		linkText(u"/outer"_s, tr("Open link"), tr("Open link"));
	}
	span.cursor.setPosition(start);
	span.cursor.setPosition(edit.position(), QTextCursor::KeepAnchor);
	edit.endEditBlock();
}

void MarkdownDocument::resizeImages(qreal width)
{
	if(width <= 0 || qFuzzyCompare(width, m_columnWidth))
	{
		return;
	}
	m_columnWidth = width;
	for(auto& span : m_images)
	{
		if(!span.thumbnail.isNull())
		{
			writeImage(span);
		}
	}
}

bool MarkdownDocument::previewsPending() const
{
	return std::ranges::any_of(m_images, [](const auto& span) { return span.thumbnail.isNull() && span.error.isEmpty(); });
}

void MarkdownDocument::updateImageVisibility(QQuickItem* item)
{
	if(m_pendingUpdate != PendingUpdate::None)
	{
		flushUpdate();
	}
	if(!m_textDocument || m_images.isEmpty())
	{
		return;
	}
	const QRectF visible = item ? previewVisibleRect(item) : QRectF();
	if(item)
	{
		resizeImages(item->width());
	}
	for(auto& span : m_images)
	{
		span.visible = intersectsImage(span.cursor, visible);
	}
	requestInlineImages(item);
}

void MarkdownDocument::requestInlineImages(QQuickItem* item)
{
	QSet<QString> wanted;
	for(const auto& span : std::as_const(m_images))
	{
		if(span.visible && span.error.isEmpty() && span.thumbnail.isNull())
		{
			wanted.insert(span.id);
		}
	}
	const QStringList active = m_responses.keys();
	for(const QString& id : active)
	{
		if(!wanted.contains(id))
		{
			cancelResponse(id);
		}
	}
	QQmlEngine* engine = qmlEngine(this);
	auto* provider = engine ? dynamic_cast<QQuickAsyncImageProvider*>(engine->imageProvider(u"chatimage"_s)) : nullptr;
	const QString sid = m_imageContext.value(u"sessionId"_s).toString();
	for(auto& span : m_images)
	{
		const QString id = span.id;
		if(!wanted.remove(id) || m_responses.contains(id))
		{
			continue;
		}
		const QString key = sid + u'/' + id + (span.retry ? u"?retry=1"_s : QString());
		const QSize target = (QSizeF(ThumbnailWidth, ThumbnailHeight) * m_devicePixelRatio).toSize();
		auto* response = provider ? provider->requestImageResponse(key, target) : nullptr;
		if(!response)
		{
			applyInlineImage(id, {}, u"preview_unavailable"_s);
			continue;
		}
		m_responses.insert(id, response);
		if(auto* request = dynamic_cast<PreviewRequest*>(response))
		{
			request->setVisibilityCheck([doc = QPointer(this), view = QPointer(item), id, response] {
				if(!doc || !view || !doc->m_textDocument || doc->m_responses.value(id) != response)
				{
					return false;
				}
				const QRectF visible = previewVisibleRect(view);
				return std::ranges::any_of(doc->m_images, [&](const auto& image) {
					return image.id == id && intersectsImage(image.cursor, visible);
				});
			});
		}
		connect(response, &QQuickImageResponse::finished, response, &QObject::deleteLater);
		connect(response, &QQuickImageResponse::finished, this, [this, id, response] {
			if(m_responses.value(id) != response || !m_textDocument)
			{
				return;
			}
			m_responses.remove(id);
			const QString error = response->errorString();
			if(error == u"preview_offscreen")
			{
				return;
			}
			std::unique_ptr<QQuickTextureFactory> texture(error.isEmpty() ? response->textureFactory() : nullptr);
			applyInlineImage(id, texture ? texture->image() : QImage(), error);
		});
	}
}

void MarkdownDocument::trackPosition(int position)
{
	m_readingCursor = QTextCursor(m_textDocument);
	m_readingCursor.setPosition(position);
}

void MarkdownDocument::previewRetrying(const QString& id)
{
	const bool pending = m_responses.contains(id);
	bool changed = false;
	for(auto& span : m_images)
	{
		if(span.id != id)
		{
			continue;
		}
		// Dispatch consumes the retry, even if scrolling cancels delivery before the reply.
		span.retry = false;
		if(pending || (span.error.isEmpty() && span.thumbnail.isNull()))
		{
			continue;
		}
		if(!changed)
		{
			emit imageLayoutChanging();
			changed = true;
		}
		span.thumbnail = {};
		span.error.clear();
		writeImage(span);
	}
	if(changed)
	{
		emit imageActionsChanged();
		emit imageLayoutChanged();
	}
}

void MarkdownDocument::applyInlineImage(const QString& id, const QImage& image, const QString& error)
{
	emit imageLayoutChanging();
	for(auto& span : m_images)
	{
		if(span.id != id || !span.cursor.hasSelection())
		{
			continue;
		}
		span.thumbnail = image;
		span.thumbnail.setDevicePixelRatio(m_devicePixelRatio);
		span.error = image.isNull() && error.isEmpty() ? u"preview_invalid_image"_s : error;
		span.retry = false;
		writeImage(span);
	}
	emit imageActionsChanged();
	emit imageLayoutChanged();
}

QVariantList MarkdownDocument::imageActions() const
{
	QVariantList actions;
	for(const auto& span : m_images)
	{
		for(const auto& entry : span.actions)
		{
			QVariantMap action = entry.toMap();
			action.insert(u"position"_s, span.cursor.selectionStart() + action.value(u"offset"_s).toInt());
			actions.append(action);
		}
	}
	return actions;
}

QString MarkdownDocument::inlineImageTip(const QString& link) const
{
	for(const auto& span : m_images)
	{
		for(const auto& entry : span.actions)
		{
			const QVariantMap action = entry.toMap();
			if(link != action.value(u"link"_s).toString())
			{
				continue;
			}
			const QString label = action.value(u"label"_s).toString();
			if(link == span.link && !span.anchor.title.isEmpty())
			{
				return label + u" · "_s + span.anchor.title;
			}
			const QString host = QUrl(link.endsWith(u"/outer") ? span.anchor.outerHref : span.anchor.src).host();
			return host.isEmpty() ? label : label + u" · "_s + host;
		}
	}
	return {};
}

QVariantMap MarkdownDocument::inlineImageForExport(const QString& link, QQuickItem* view) const
{
	if(link.isEmpty() || !view || !m_enabled || m_streaming || !m_textDocument
	   || !m_importedPreview || m_imageContext.isEmpty() || m_imageContext != m_importedImageContext)
	{
		return {};
	}
	const QString sessionId = m_imageContext.value(u"sessionId"_s).toString();
	if(sessionId.isEmpty())
	{
		return {};
	}
	const QRectF visible = previewVisibleRect(view);
	if(visible.isEmpty())
	{
		return {};
	}
	for(const auto& span : std::as_const(m_images))
	{
		if(span.link != link)
		{
			continue;
		}
		if(span.thumbnail.isNull() || !span.error.isEmpty() || !span.cursor.hasSelection()
		   || !intersectsImage(span.cursor, visible))
		{
			return {};
		}
		QVariantMap out = span.picture;
		out.insert(u"sessionId"_s, sessionId);
		return out;
	}
	return {};
}

bool MarkdownDocument::activateInlineImage(const QString& link)
{
	if(inlineImageTip(link).isEmpty())
	{
		return false;
	}
	for(const auto& span : std::as_const(m_images))
	{
		if(!link.startsWith(span.link))
		{
			continue;
		}
		if(link == span.link)
		{
			emit imageActivated(span.picture);
		}
		else if(link.endsWith(u"/copy"))
		{
			emit copyAddress(span.anchor.src);
		}
		else if(link.endsWith(u"/retry"))
		{
			const QString id = span.id;
			emit imageLayoutChanging();
			for(auto& other : m_images)
			{
				if(other.id == id)
				{
					other.error.clear();
					other.retry = true;
					writeImage(other);
				}
			}
			emit imageActionsChanged();
			emit imageLayoutChanged();
		}
		else
		{
			emit openLink(link.endsWith(u"/outer") ? span.anchor.outerHref : span.anchor.src);
		}
		return true;
	}
	return false;
}

QString MarkdownDocument::copyText(int start, int end) const
{
	QTextCursor selection(m_textDocument);
	selection.setPosition(start);
	selection.setPosition(end, QTextCursor::KeepAnchor);
	QString text = selection.selectedText();
	// Both indexes are in document order. Merge from the right so a longer
	// replacement never changes any yet-to-be-expanded document offset.
	auto image = m_images.crbegin();
	auto code = m_code.crbegin();
	while(image != m_images.crend() || code != m_code.crend())
	{
		if(code != m_code.crend() && (image == m_images.crend() || code->cursor.position() > image->cursor.selectionStart()))
		{
			const int pos = code->cursor.position();
			if(pos >= start && pos < end)
			{
				text.replace(pos - start, 1, code->text);
			}
			++code;
		}
		else
		{
			const int left = std::max(start, image->cursor.selectionStart());
			const int right = std::min(end, image->cursor.selectionEnd());
			if(left < right)
			{
				text.replace(left - start, right - left, image->picture.value(u"name"_s).toString());
			}
			++image;
		}
	}
	return text;
}
