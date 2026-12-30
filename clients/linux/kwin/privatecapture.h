#pragma once

#include <compositor.h>
#include <core/rendertarget.h>
#include <core/renderviewport.h>
#include <effect/effect.h>
#include <opengl/glframebuffer.h>
#include <opengl/gltexture.h>
#if __has_include(<core/backendoutput.h>)
#include <main.h>
#include <opengl/eglcontext.h>
#else
#include <opengl/openglcontext.h>
#endif
#include <scene/itemrenderer.h>
#include <scene/windowitem.h>
#include <scene/workspacescene.h>
#include <wayland/clientconnection.h>
#include <wayland/surface.h>
#include <QPointer>
#include <QTimer>
#include <QDBusServiceWatcher>
#include <epoxy/gl.h>

namespace Freefall {
// Like KWin's WindowScreenCastSource, draw just this window into a
// cleared offscreen framebuffer. Never sample the composited desktop.
inline QByteArray readWindow(KWin::Window *window)
{
    using namespace KWin;
    if (!effects || !effects->isOpenGLCompositing() || !effects->makeOpenGLContextCurrent()
        || !window->windowItem())
        return {};
    const auto rect = window->clientGeometry();
    const auto size = rect.size().toSize();
    if (size.isEmpty() || size.width() > 8192 || size.height() > 8192
        || size.width() * size.height() > 16000000)
        return {};
#if __has_include(<core/backendoutput.h>)
    auto *context = EglContext::currentContext();
#else
    auto *context = OpenGlContext::currentContext();
#endif
    if (!context || glIsEnabled(GL_SCISSOR_TEST))
        return {};
    GLint alignment = 0;
    glGetIntegerv(GL_PACK_ALIGNMENT, &alignment);
    GLboolean writable[4] = {};
    glGetBooleanv(GL_COLOR_WRITEMASK, writable);
    if (alignment < 1 || alignment > 4 || !writable[0] || !writable[1] || !writable[2] || !writable[3])
        return {};
    for (GLenum name : {GL_PIXEL_PACK_BUFFER_BINDING, GL_PACK_ROW_LENGTH, GL_PACK_SKIP_ROWS, GL_PACK_SKIP_PIXELS}) {
        GLint value = -1;
        glGetIntegerv(name, &value);
        if (value != 0)
            return {};
    }
    if (context->supportsPackInvert()) {
        GLboolean invert = GL_TRUE;
        glGetBooleanv(GL_PACK_INVERT_MESA, &invert);
        if (invert)
            return {};
    }
    auto texture = GLTexture::allocate(GL_RGBA8, size);
    if (!texture)
        return {};
    GLFramebuffer buffer(texture.get());
    if (!buffer.valid())
        return {};
    RenderTarget target(&buffer);
#if __has_include(<core/backendoutput.h>)
    RenderViewport viewport(rect, 1, target, QPoint());
    auto *scene = kwinApp()->scene();
#else
    RenderViewport viewport(rect, 1, target);
    auto *scene = Compositor::self()->scene();
#endif
    if (!scene || !scene->renderer())
        return {};
    auto *renderer = scene->renderer();
    QByteArray rgba(size.width() * size.height() * 4, 0);
    renderer->beginFrame(target, viewport);
    glClearColor(0, 0, 0, 0);
    glClear(GL_COLOR_BUFFER_BIT);
    renderer->renderItem(target, viewport, window->windowItem(), Scene::PAINT_WINDOW_TRANSFORMED,
#if __has_include(<core/backendoutput.h>)
                         Region::infinite(), WindowPaintData{}, {}, {});
#else
                         infiniteRegion(), WindowPaintData{});
#endif
    context->glReadnPixels(0, 0, size.width(), size.height(), GL_RGBA, GL_UNSIGNED_BYTE, rgba.size(), rgba.data());
    renderer->endFrame();
    if (glGetError() != GL_NO_ERROR)
        return {};
    return rgba;
}
}
