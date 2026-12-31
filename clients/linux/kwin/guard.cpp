// KWin safety bridge. Never accepts input requests, reads typed
// characters, exports keystrokes, or changes the compositor's event flow.
#include "echo.h"
#include <plugin.h>
#include <core/output.h>
#if __has_include(<core/backendoutput.h>)
#include <core/backendoutput.h>
#endif
#include <core/renderloop.h>
#include <effect/effecthandler.h>
#include <pointer_input.h>
#include <input_event.h>
#include <input_event_spy.h>
#include <wayland/seat.h>
#include <wayland_server.h>
#include <window.h>
#include <keyboard_input.h>
#include <xkb.h>
#include <xkbcommon/xkbcommon.h>
#include <workspace.h>
#include <QDBusConnectionInterface>
#include <QDBusContext>
#include <QDBusMessage>
#include <QFileInfo>

#include "privatecapture.h"
using namespace KWin;
#if __has_include(<core/backendoutput.h>)
using Output = KWin::LogicalOutput;
#endif

class Guard final : public Plugin, public InputEventSpy, protected QDBusContext {
    Q_OBJECT
    Q_CLASSINFO("D-Bus Interface", "ai.freefall.Guard")
    quint64 activity = 0;
    quint64 stop = 0;
    quint64 generation = 0;
    quint64 scene = 0;
    quint64 layoutGeneration = 0;
    static auto* backend(Output* output)
    {
#if __has_include(<core/backendoutput.h>)
        return output && !output->isPlaceholder() ? output->backendOutput() : nullptr;
#else
        return output;
#endif
    }
    static bool enabled(Output* output)
    {
        auto* device = backend(output);
        return device && device->isEnabled();
    }
    void layoutChanged() { ++layoutGeneration; }
    void trackOutput(Output* output)
    {
        layoutChanged();
        connect(output, &Output::scaleChanged, this, &Guard::layoutChanged);
        connect(output, &Output::geometryChanged, this, &Guard::layoutChanged);
        connect(output, &Output::transformChanged, this, &Guard::layoutChanged);
    }
    void changed() { ++scene; }
    void observe(Window* w)
    {
        changed();
        connect(w, &Window::damaged, this, [this, w] {
            if (sharing && shared(w))
                ++privateDamage;
        });
        connect(w, &Window::clientGeometryChanged, this, &Guard::changed);
        connect(w, &Window::frameGeometryChanged, this, &Guard::changed);
        connect(w, &Window::windowClassChanged, this, &Guard::changed);
        connect(w, &Window::desktopFileNameChanged, this, &Guard::changed);
        connect(w, &Window::hiddenChanged, this, &Guard::changed);
        connect(w, &Window::minimizedChanged, this, &Guard::changed);
        connect(w, &Window::desktopsChanged, this, &Guard::changed);
        connect(w, &Window::activitiesChanged, this, &Guard::changed);
        connect(w, &Window::opacityChanged, this, &Guard::changed);
    }
    std::chrono::microseconds escape { 0 };
    bool armed = false;
    quint64 escapeCount = 0;
    quint64 decision = 0;
    qint64 pressed = 0;
    qint64 released = 0;
    static bool controls(Window* w)
    {
        if (!w || !w->isShown() || w->caption() != QStringLiteral("Freefall Controls") || w->opacity() < 0.5)
            return false;
        // Stop can be at either edge. Require the entire client on screen
        // and reject even partial overlap above it in the stacking order.
        const auto area = w->clientGeometry();
        auto* output = workspace()->activeOutput();
        if (!enabled(output) || area.isEmpty() || !QRectF(output->geometry()).contains(area)
            || input()->findToplevel(area.center()) != w)
            return false;
        const auto stack = workspace()->stackingOrder();
        for (auto it = stack.crbegin(); it != stack.crend(); ++it) {
            auto* other = *it;
            if (other == w)
                return true;
            if (other->isShown() && other->isOnCurrentDesktop() && other->isOnCurrentActivity()
                && other->frameGeometry().intersects(area))
                return false;
        }
        return false;
    }
    static bool genuine(InputDevice* device) { return device && device->inherits("KWin::LibInput::Device"); }
    bool authorized() const
    {
        if (!calledFromDBus() || !waylandServer() || waylandServer()->isScreenLocked())
            return false;
        const auto pid = connection().interface()->servicePid(message().service());
        return pid.isValid() && pid.value()
            && QFileInfo(QString("/proc/%1/exe").arg(pid.value())).symLinkTarget() == FREEFALL_CLIENT;
    }

    quint64 privateDamage = 0;
    QPointer<ClientConnection> sharing;
    QDBusServiceWatcher watcher;
    QTimer expiry;
    QString recipient;
    bool allowed = false;
    bool shared(Window *w) const
    {
        return !w->isDeleted() && w->isShown() && w->isOnCurrentDesktop() && w->isOnCurrentActivity()
            && w->surface() && w->surface()->client() == sharing;
    }
    void revoke()
    {
        if (!recipient.isEmpty() && !allowed && effects)
            effects->hideOnScreenMessage();
        watcher.setWatchedServices({});
        expiry.stop();
        recipient.clear();
        sharing.clear();
        allowed = false;
    }

    ExpectedInput expected;
    QString controller;
    void observeInput(InputDevice* device, uint kind, double a, double b)
    {
        const bool synthetic = device && device->inherits("KWin::FakeInputDevice");
        if (!expected.consume(synthetic, kind, a, b, activity, std::chrono::steady_clock::now()))
            ++activity;
    }

public:
    Guard()
    {
        watcher.setConnection(QDBusConnection::sessionBus());
        watcher.setWatchMode(QDBusServiceWatcher::WatchForUnregistration);
        connect(&watcher, &QDBusServiceWatcher::serviceUnregistered, this, &Guard::revoke);
        expiry.setSingleShot(true);
        connect(&expiry, &QTimer::timeout, this, &Guard::revoke);
        if (waylandServer())
            connect(waylandServer(), &WaylandServer::lockStateChanged, this, &Guard::revoke);
        connect(workspace(), &Workspace::windowActivated, this, [this] { ++generation; });
        connect(workspace(), &Workspace::outputAdded, this, &Guard::trackOutput);
        connect(workspace(), &Workspace::outputRemoved, this, &Guard::layoutChanged);
        connect(workspace(), &Workspace::outputsChanged, this, &Guard::layoutChanged);
        for (auto* output : workspace()->outputs())
            trackOutput(output);
        // Remember transient changes too. An endpoint comparison alone
        // misses a vault that moved and returned while a frame was queued.
        connect(workspace(), &Workspace::windowAdded, this, &Guard::observe);
        connect(workspace(), &Workspace::windowRemoved, this, &Guard::changed);
        connect(workspace(), &Workspace::currentDesktopChanged, this, &Guard::changed);
        connect(workspace(), &Workspace::currentActivityChanged, this, &Guard::changed);
        connect(workspace(), &Workspace::stackingOrderChanged, this, &Guard::changed);
        for (auto* w : workspace()->stackingOrder())
            observe(w);
        input()->installInputEventSpy(this);
        QDBusConnection::sessionBus().registerObject(
            "/FreefallGuard", this, QDBusConnection::ExportScriptableSlots);
    }
    void pointerMotion(PointerMotionEvent* e) override
    {
        observeInput(e->device, 1, e->position.x(), e->position.y());
    }
    void pointerButton(PointerButtonEvent* e) override
    {
        observeInput(e->device, 2, e->nativeButton, e->state == PointerButtonState::Pressed);
        released = 0;
        auto* w = input()->findToplevel(e->position);
        if (!genuine(e->device) || e->button != Qt::LeftButton || !controls(w)) {
            pressed = 0;
            return;
        }
        if (e->state == PointerButtonState::Pressed) {
            pressed = w->pid();
        } else {
            if (pressed && w->pid() == pressed) {
                released = pressed;
                ++decision;
            }
            pressed = 0;
        }
    }
    void pointerAxis(PointerAxisEvent* e) override
    {
        observeInput(e->device, 3, e->orientation == Qt::Horizontal, e->delta);
    }
#if __has_include(<core/backendoutput.h>)
    void touchDown(TouchDownEvent*) override { ++activity; }
    void touchMotion(TouchMotionEvent*) override { ++activity; }
    void tabletToolAxisEvent(TabletToolAxisEvent*) override { ++activity; }
    void tabletToolTipEvent(TabletToolTipEvent*) override { ++activity; }
#else
    void touchDown(qint32, const QPointF&, std::chrono::microseconds) override { ++activity; }
    void touchMotion(qint32, const QPointF&, std::chrono::microseconds) override { ++activity; }
    void tabletToolAxisEvent(TabletEvent*) override { ++activity; }
    void tabletToolTipEvent(TabletEvent*) override { ++activity; }
#endif
    void keyboardKey(KeyboardKeyEvent* e) override
    {
        pressed = released = 0;
        const auto last = activity;
        observeInput(e->device, 4, e->nativeScanCode, e->state == KeyboardKeyState::Pressed);
        if (activity == last)
            return;
        if (sharing && !allowed && genuine(e->device) && e->state == KeyboardKeyState::Pressed) {
            auto *front = workspace()->activeWindow();
            if (e->key == Qt::Key_F12 && e->modifiers == (Qt::ControlModifier | Qt::ShiftModifier)
                && front && shared(front) && !waylandServer()->isScreenLocked()) {
                allowed = true;
                expiry.stop();
                effects->hideOnScreenMessage();
            } else if (e->key == Qt::Key_Escape) {
                revoke();
            }
        }
        if (e->key != Qt::Key_Escape || e->state != KeyboardKeyState::Pressed)
            return;
        ++escapeCount;
        if (armed && e->timestamp >= escape && e->timestamp - escape <= std::chrono::seconds(1)) {
            ++stop;
            revoke();
            armed = false;
        } else {
            escape = e->timestamp;
            armed = true;
        }
    }

public Q_SLOTS:
    Q_SCRIPTABLE QStringList requestWindows(uint pid)
    {
        if (!authorized() || !pid || !effects || !recipient.isEmpty())
            return {};
        for (auto *w : workspace()->stackingOrder()) {
            if (!w->isShown() || !w->surface() || w->surface()->client()->processId() != int(pid))
                continue;
            const auto name = QFileInfo(QString("/proc/%1/exe").arg(pid)).symLinkTarget();
            if (name.isEmpty() || !effects->isOpenGLCompositing())
                return {};
            sharing = w->surface()->client();
            connect(sharing, &QObject::destroyed, this, [this] {
                if (!sharing)
                    revoke();
            });
            recipient = message().service();
            watcher.setWatchedServices({recipient});
            allowed = false;
            expiry.start(30000);
            effects->showOnScreenMessage(
                QStringLiteral("Share %1 (PID %2) windows and dialogs with Freefall, including covered content?\n"
                               "Focus the app and press Ctrl+Shift+F12 to allow this session or Escape to cancel.")
                    .arg(name.toHtmlEscaped()).arg(pid));
            return {QStringLiteral("pending")};
        }
        return {};
    }

    Q_SCRIPTABLE QStringList sharedWindows()
    {
        if (!authorized() || !sharing || recipient != message().service())
            return {};
        if (!allowed)
            return {QStringLiteral("pending")};
        QStringList result{QString::number(scene + privateDamage)};
        for (auto *w : workspace()->stackingOrder()) {
            if (!w->surface() || w->surface()->client()->processId() != sharing->processId())
                continue;
            if (!shared(w))
                return {};
            const QRect r = w->clientGeometry().toRect();
            if (r.isEmpty() || QRectF(r) != w->clientGeometry())
                return {};
            result << w->internalId().toString() << QString::number(r.x()) << QString::number(r.y())
                   << QString::number(r.width()) << QString::number(r.height())
                   << w->resourceClass() << w->desktopFileName();
        }
        return result;
    }

    Q_SCRIPTABLE QByteArray windowPixels(qulonglong epoch, const QString &id)
    {
        if (!authorized() || !sharing || !allowed || recipient != message().service() || epoch != scene + privateDamage)
            return {};
        for (auto *w : workspace()->stackingOrder()) {
            if (shared(w) && w->internalId().toString() == id)
                return Freefall::readWindow(w);
        }
        return {};
    }

    Q_SCRIPTABLE QStringList expect(uint kind, double a, double b, qulonglong baseline)
    {
        if (!authorized() || baseline != activity
            || !expected.arm(kind, a, b, activity, std::chrono::steady_clock::now()))
            return {};
        controller = message().service();
        return { QStringLiteral("1") };
    }

    Q_SCRIPTABLE QStringList delivered()
    {
        if (!authorized() || controller != message().service())
            return {};
        return { QString::number(expected.delivered(activity)) };
    }

    Q_SCRIPTABLE QStringList counters(uint parent)
    {
        if (!authorized())
            return {};
        return { QString::number(activity), QString::number(stop), QString::number(decision),
            QString::number(escapeCount), QString::number(parent && parent == released) };
    }

    // Return the layout, never the text to be typed. KDE 6.3's
    // NotifyKeyboardKeysym can silently substitute a different level.
    Q_SCRIPTABLE QStringList layout()
    {
        if (!authorized())
            return {};
        auto* keyboard = input()->keyboard()->xkb();
        if (!keyboard || !keyboard->keymap() || (keyboard->lockedModifiers() & ~Xkb::Num))
            return {};
        auto* map = keyboard->keymap();
        const auto group = keyboard->currentLayout();
        QStringList result;
        auto state = std::unique_ptr<xkb_state, decltype(&xkb_state_unref)>(xkb_state_new(map), xkb_state_unref);
        if (!state)
            return {};
        const auto shift = xkb_keymap_mod_get_index(map, XKB_MOD_NAME_SHIFT);
        if (shift >= 32)
            return {};
        for (unsigned level = 0; level < 2; ++level) {
            xkb_state_update_mask(state.get(), level << shift, 0, 0, 0, 0, group);
            for (unsigned key = 9; key <= 255; ++key) {
                const auto symbol = xkb_state_key_get_one_sym(state.get(), key);
                if (symbol != XKB_KEY_NoSymbol)
                    result << QString::number(symbol) << QString::number(key - 8) << QString::number(level);
            }
        }
        return result;
    }

    // A stream can go idle just as a frame becomes ambiguous. Request
    // fresh damage without moving the pointer or changing any windows.
    Q_SCRIPTABLE QStringList repaint()
    {
        if (!authorized() || !effects)
            return {};
        effects->addRepaintFull();
        return { QStringLiteral("1") };
    }

    Q_SCRIPTABLE QStringList outputNames(quint64 layout)
    {
        if (!authorized() || layout != layoutGeneration)
            return {};
        QStringList names;
        for (auto* output : workspace()->outputs()) {
            if (enabled(output))
                names << output->name();
        }
        return names;
    }

    Q_SCRIPTABLE QStringList outputLayout()
    {
        if (!authorized())
            return {};
        QStringList boxes { QString::number(layoutGeneration) };
        for (auto* output : workspace()->outputs()) {
            if (!enabled(output))
                continue;
            auto r = output->geometry();
            boxes << QString::number(r.x()) << QString::number(r.y()) << QString::number(r.width())
                  << QString::number(r.height());
        }
        return boxes;
    }

    // The desktop uses the on-screen-display layer only for its
    // click-through marks. Older guards cannot separate them from controls.
    Q_SCRIPTABLE QStringList drawingLayers()
    {
        return authorized() ? QStringList{QStringLiteral("osd")} : QStringList{};
    }

    Q_SCRIPTABLE QStringList snapshotV3(double x, double y, uint kind, uint selected, quint64 layout)
    {
        if (!authorized())
            return {};
        auto* seat = waylandServer()->seat();
        auto* front = workspace()->activeWindow();
        if (!seat || !front || !front->surface() || seat->focusedKeyboardSurface() != front->surface())
            return {};
        const bool usePoint = kind == 1;
        if (kind == 2 && (input()->globalPointer() - QPointF(x, y)).manhattanLength() > 1)
            return {};
        auto* hit = input()->findToplevel(usePoint ? QPointF(x, y) : input()->globalPointer());
        if (!usePoint && hit && seat->focusedPointerSurface() != hit->surface())
            hit = nullptr;
        // The active output follows the user, independently of sharing.
        if (layout != layoutGeneration)
            return {};
        Output* output = nullptr;
        for (auto* candidate : workspace()->outputs()) {
            if (enabled(candidate) && selected-- == 0) {
                output = candidate;
                break;
            }
        }
        auto* device = backend(output);
        if (!device || !device->isEnabled() || !device->renderLoop())
            return {};
        // KWin's OutputScreenCastSource uses this clock for SPA_META_Header.
        const auto presented = device->renderLoop()->lastPresentationTimestamp().count();
        const auto client = front->clientGeometry().toRect();
        QStringList result { QString::number(client.x()), QString::number(client.y()),
            QString::number(client.width()), QString::number(client.height()), QString::number(scene), QString::number(presented),
            QString::number(int(input()->pointer()->buttons())), QString::number(activity), QString::number(stop),
            front->internalId().toString() + QString::number(generation),
            hit && hit->surface() ? hit->internalId().toString() + QString::number(generation) : QString(),
            QString::number(int(input()->keyboardModifiers())),
            QString::number(input()->globalPointer().x(), 'g', 17),
            QString::number(input()->globalPointer().y(), 'g', 17) };
        for (auto* w : workspace()->stackingOrder()) {
            if (!w->isShown() || !w->isOnCurrentDesktop() || !w->isOnCurrentActivity())
                continue;
            auto box = w->frameGeometry().toAlignedRect();
            const bool indicator = controls(w);
            result << w->internalId().toString() + QString::number(generation) << QString::number(w->pid())
                   << w->resourceClass() << w->desktopFileName() << QString::number(box.x())
                   << QString::number(box.y()) << QString::number(box.width()) << QString::number(box.height())
                   << QString::number(indicator ? 1 : (w->isOnScreenDisplay() ? 2 : 0));
        }
        return result;
    }
};

class Factory final : public PluginFactory {
    Q_OBJECT
    Q_PLUGIN_METADATA(IID PluginFactory_iid FILE "guard.json")
    Q_INTERFACES(KWin::PluginFactory)
public:
    std::unique_ptr<Plugin> create() const override { return std::make_unique<Guard>(); }
};
#include "guard.moc"
