#define WL_EGL_PLATFORM 1
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <X11/Xlib.h>
#include <X11/Xutil.h>
#include <X11/extensions/shape.h>
#include <wayland-client.h>
#include <wayland-egl.h>
#include <mpv/client.h>
#include <mpv/render_gl.h>
#include <pthread.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <glob.h>
#include <math.h>
#include <sys/stat.h>
#include <unistd.h>
#include <stdlib.h>
#include <string.h>
#include "viewporter-client-protocol.h"

#define VIDEO_CUTOUTS 8

int video_initialize(void) {
    return XInitThreads() != 0;
}

struct video {
    Display *x_display;
    Window x_parent, x_child;
    Colormap x_colormap;
    struct wl_display *display;
    struct wl_surface *parent;
    struct wl_event_queue *queue;
    struct wl_registry *registry;
    struct wl_compositor *compositor;
    struct wl_subcompositor *subcompositor;
    struct wp_viewporter *viewporter;
    struct wp_viewport *viewport;
    struct wl_surface *surface;
    struct wl_subsurface *subsurface;
    struct wl_egl_window *window;
    EGLDisplay egl_display;
    EGLContext context;
    EGLSurface egl_surface;
    pthread_mutex_t mutex;
    pthread_cond_t condition;
    pthread_t worker;
    int started, stop, status, wake, geometry_dirty, x11, notify_fd;
    int hidden;
    int x, y, width, height, pixel_width, pixel_height;
    /* X11 only: window rectangles of what the app draws over the video. */
    XRectangle cutouts[VIDEO_CUTOUTS];
    int cutout_count;
    /* X11 only: a dialog's backdrop dims the window, so the video darkens with it. */
    int dimmed;
    mpv_handle *core;
};

static void global(void *data, struct wl_registry *registry, uint32_t name,
                   const char *interface, uint32_t version) {
    struct video *v = data;
    if (strcmp(interface, "wl_compositor") == 0)
        v->compositor = wl_registry_bind(registry, name, &wl_compositor_interface,
                                        version < 4 ? version : 4);
    if (strcmp(interface, "wl_subcompositor") == 0)
        v->subcompositor = wl_registry_bind(registry, name, &wl_subcompositor_interface, 1);
    if (strcmp(interface, "wp_viewporter") == 0)
        v->viewporter = wl_registry_bind(registry, name, &wp_viewporter_interface, 1);
}
static void global_remove(void *data, struct wl_registry *registry, uint32_t name) {
    (void)data; (void)registry; (void)name;
}
static const struct wl_registry_listener registry_listener = {global, global_remove};
static void surface_enter(void *data, struct wl_surface *surface, struct wl_output *output) {
    (void)data; (void)surface; (void)output;
}
static void surface_leave(void *data, struct wl_surface *surface, struct wl_output *output) {
    (void)data; (void)surface; (void)output;
}
static const struct wl_surface_listener surface_listener = {
    .enter = surface_enter, .leave = surface_leave,
};

/* Serialized by the Rust owner; safe on the actor or window thread. */
void video_stop(struct video *v) {
    if (!v->started) return;
    pthread_mutex_lock(&v->mutex);
    v->stop = 1;
    pthread_cond_signal(&v->condition);
    pthread_mutex_unlock(&v->mutex);
    pthread_join(v->worker, NULL);
    v->started = 0;
    v->core = NULL;
}

/* Cleanup runs in the background; Rust fences it before the window/display dies. */
void video_destroy(struct video *v) {
    if (!v) return;
    video_stop(v);
    if (v->egl_display != EGL_NO_DISPLAY) {
        if (v->egl_surface != EGL_NO_SURFACE) eglDestroySurface(v->egl_display, v->egl_surface);
        if (v->context != EGL_NO_CONTEXT) eglDestroyContext(v->egl_display, v->context);
        /* Only the X11 display belongs to us; Wayland's may be shared with GPUI. */
        if (v->x_display) eglTerminate(v->egl_display);
    }
    if (v->x_child) XDestroyWindow(v->x_display, v->x_child);
    if (v->x_colormap) XFreeColormap(v->x_display, v->x_colormap);
    if (v->x_display) XCloseDisplay(v->x_display);
    if (v->window) wl_egl_window_destroy(v->window);
    if (v->viewport) wp_viewport_destroy(v->viewport);
    if (v->subsurface) wl_subsurface_destroy(v->subsurface);
    if (v->surface) wl_surface_destroy(v->surface);
    if (v->viewporter) wp_viewporter_destroy(v->viewporter);
    if (v->subcompositor) wl_subcompositor_destroy(v->subcompositor);
    if (v->compositor) wl_compositor_destroy(v->compositor);
    if (v->registry) wl_registry_destroy(v->registry);
    if (v->display) wl_display_flush(v->display);
    if (v->queue) wl_event_queue_destroy(v->queue);
    pthread_cond_destroy(&v->condition);
    pthread_mutex_destroy(&v->mutex);
    free(v);
}

struct video *video_create(void *display, void *parent) {
    struct video *v = calloc(1, sizeof(*v));
    if (!v) return NULL;
    pthread_mutex_init(&v->mutex, NULL);
    pthread_cond_init(&v->condition, NULL);
    v->display = display;
    v->parent = parent;
    v->egl_display = EGL_NO_DISPLAY;
    v->context = EGL_NO_CONTEXT;
    v->egl_surface = EGL_NO_SURFACE;
    v->queue = wl_display_create_queue(v->display);
    if (!v->queue) goto fail;
    struct wl_display *wrapper = wl_proxy_create_wrapper(v->display);
    if (!wrapper) goto fail;
    wl_proxy_set_queue((struct wl_proxy *)wrapper, v->queue);
    v->registry = wl_display_get_registry(wrapper);
    wl_proxy_wrapper_destroy(wrapper);
    if (!v->registry) goto fail;
    wl_registry_add_listener(v->registry, &registry_listener, v);
    if (wl_display_roundtrip_queue(v->display, v->queue) < 0) goto fail;
    if (!v->compositor || !v->subcompositor || !v->viewporter) goto fail;
    v->surface = wl_compositor_create_surface(v->compositor);
    if (!v->surface) goto fail;
    wl_surface_add_listener(v->surface, &surface_listener, v);
    v->subsurface = wl_subcompositor_get_subsurface(v->subcompositor, v->surface, v->parent);
    if (!v->subsurface) goto fail;
    wl_subsurface_set_desync(v->subsurface);
    wl_subsurface_place_below(v->subsurface, v->parent);
    v->viewport = wp_viewporter_get_viewport(v->viewporter, v->surface);
    if (!v->viewport) goto fail;
    struct wl_region *input = wl_compositor_create_region(v->compositor);
    if (!input) goto fail;
    wl_surface_set_input_region(v->surface, input);
    wl_region_destroy(input);
    wl_surface_set_buffer_scale(v->surface, 1);
    v->window = wl_egl_window_create(v->surface, 1, 1);
    if (!v->window) goto fail;

    return v;
fail:
    video_destroy(v);
    return NULL;
}

struct video *video_create_x11(unsigned long parent) {
    struct video *v = calloc(1, sizeof(*v));
    if (!v) return NULL;
    pthread_mutex_init(&v->mutex, NULL);
    pthread_cond_init(&v->condition, NULL);
    v->x_parent = parent;
    v->egl_display = EGL_NO_DISPLAY;
    v->context = EGL_NO_CONTEXT;
    v->egl_surface = EGL_NO_SURFACE;
    v->x11 = 1;
    return v;
}

int video_resize(struct video *v, int x, int y, int width, int height, int pixel_width, int pixel_height) {
    if (width < 1 || height < 1 || pixel_width < 1 || pixel_height < 1) return 0;
    pthread_mutex_lock(&v->mutex);
    int pos_changed = v->x != x || v->y != y;
    int size_changed = v->width != width || v->height != height ||
                       v->pixel_width != pixel_width || v->pixel_height != pixel_height;
    if (!pos_changed && !size_changed) {
        pthread_mutex_unlock(&v->mutex);
        return 1;
    }
    v->x = x; v->y = y; v->width = width; v->height = height;
    v->pixel_width = pixel_width; v->pixel_height = pixel_height;
    if (!v->x11) {
        if (pos_changed) wl_subsurface_set_position(v->subsurface, x, y);
    }
    /* On Wayland, a position-only move commits with the parent surface and needs
       no GL re-render or buffer swap; only size changes touch the viewport and EGL window. */
    if (v->x11 || size_changed) {
        v->geometry_dirty = 1;
        pthread_cond_signal(&v->condition);
    }
    pthread_mutex_unlock(&v->mutex);
    return 1;
}

void video_set_hidden(struct video *v, int hidden) {
    pthread_mutex_lock(&v->mutex);
    if (v->hidden != hidden) {
        v->hidden = hidden;
        /* Redraw even a paused frame when the window is shown again. */
        if (!hidden) v->geometry_dirty = 1;
        pthread_cond_signal(&v->condition);
    }
    pthread_mutex_unlock(&v->mutex);
}

/* An X11 child window covers its parent, so the app's dialogs and menus over the video
   are cut out of it, and a dialog's backdrop is drawn into it. A Wayland subsurface sits
   below the window and needs neither. `rects` holds x, y, width and height in window
   pixels for each cutout. */
int video_set_cutouts(struct video *v, const int *rects, int count, int dimmed) {
    if (!v->x11 || count < 0 || count > VIDEO_CUTOUTS) return 0;
    XRectangle cutouts[VIDEO_CUTOUTS];
    for (int i = 0; i < count; i++) {
        const int *r = rects + 4 * i;
        if (r[2] < 1 || r[3] < 1 || r[0] < -32768 || r[1] < -32768 ||
            r[0] + r[2] > 32767 || r[1] + r[3] > 32767 || r[2] > 65535 || r[3] > 65535)
            return 0;
        cutouts[i] = (XRectangle){ r[0], r[1], r[2], r[3] };
    }
    pthread_mutex_lock(&v->mutex);
    dimmed = dimmed != 0;
    if (v->cutout_count != count || v->dimmed != dimmed ||
        memcmp(v->cutouts, cutouts, count * sizeof(XRectangle)) != 0) {
        memcpy(v->cutouts, cutouts, count * sizeof(XRectangle));
        v->cutout_count = count;
        v->dimmed = dimmed;
        v->geometry_dirty = 1;
        pthread_cond_signal(&v->condition);
    }
    pthread_mutex_unlock(&v->mutex);
    return 1;
}

static void wake_worker(void *data) {
    struct video *v = data;
    pthread_mutex_lock(&v->mutex);
    v->wake = 1;
    pthread_cond_signal(&v->condition);
    pthread_mutex_unlock(&v->mutex);
}
/* Before 0.42, mpv leaves the padding in its scaler weight tables uninitialized.
   A NaN or infinity there can reach the weights beside it through linear
   filtering, even at zero weight, and turn every frame black. Clear them. */
static void GL_APIENTRY upload_texture(GLenum target, GLint level, GLint internal_format,
    GLsizei width, GLsizei height, GLint border, GLenum format, GLenum type, const void *pixels) {
    float *weights = NULL;
    if (type == GL_FLOAT && format == GL_RGBA && pixels) {
        size_t count = (size_t)width * height * 4;
        weights = malloc(count * sizeof(*weights));
        if (weights) {
            memcpy(weights, pixels, count * sizeof(*weights));
            /* Half floats turn anything larger into infinity. */
            for (size_t i = 0; i < count; i++)
                if (!(fabsf(weights[i]) <= 65504.0f)) weights[i] = 0;
        }
    }
    glTexImage2D(target, level, internal_format, width, height, border, format, type,
        weights ? weights : pixels);
    free(weights);
}
static void *get_proc_address(void *context, const char *name) {
    (void)context;
    if (!strcmp(name, "glTexImage2D")) return (void *)upload_texture;
    return (void *)eglGetProcAddress(name);
}
static GLuint compile_shader(GLenum type, const char *source) {
    GLuint shader = glCreateShader(type);
    if (!shader) return 0;
    glShaderSource(shader, 1, &source, NULL);
    glCompileShader(shader);
    GLint compiled = 0;
    glGetShaderiv(shader, GL_COMPILE_STATUS, &compiled);
    if (compiled) return shader;
    glDeleteShader(shader);
    return 0;
}

/* Draws music.youtube.com's 30% black dialog backdrop over the frame, as the app
   draws it over the rest of the window. */
static int draw_dim(GLuint *program, int width, int height) {
    if (!*program) {
        GLuint vertex = compile_shader(GL_VERTEX_SHADER,
            "attribute vec2 position;\n"
            "void main() { gl_Position = vec4(position, 0.0, 1.0); }\n");
        GLuint fragment = compile_shader(GL_FRAGMENT_SHADER,
            "precision mediump float;\n"
            "void main() { gl_FragColor = vec4(0.0, 0.0, 0.0, 0.3); }\n");
        GLuint linked = vertex && fragment ? glCreateProgram() : 0;
        if (linked) {
            glAttachShader(linked, vertex);
            glAttachShader(linked, fragment);
            glBindAttribLocation(linked, 0, "position");
            glLinkProgram(linked);
            GLint status = 0;
            glGetProgramiv(linked, GL_LINK_STATUS, &status);
            if (!status) { glDeleteProgram(linked); linked = 0; }
        }
        if (vertex) glDeleteShader(vertex);
        if (fragment) glDeleteShader(fragment);
        if (!linked) return 0;
        *program = linked;
    }
    static const GLfloat corners[] = {-1, -1, 1, -1, -1, 1, 1, 1};
    glBindFramebuffer(GL_FRAMEBUFFER, 0);
    glViewport(0, 0, width, height);
    glDisable(GL_SCISSOR_TEST);
    glEnable(GL_BLEND);
    glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
    glUseProgram(*program);
    glBindBuffer(GL_ARRAY_BUFFER, 0);
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, corners);
    glEnableVertexAttribArray(0);
    glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
    glDisableVertexAttribArray(0);
    glUseProgram(0);
    glDisable(GL_BLEND);
    return 1;
}

static int initialize_egl(struct video *v) {
    XWindowAttributes parent_attributes;
    if (v->x11) {
        v->x_display = XOpenDisplay(NULL);
        if (!v->x_display) return 0;
        if (!XGetWindowAttributes(v->x_display, v->x_parent, &parent_attributes)) return 0;
        int shape_event, shape_error;
        if (!XShapeQueryExtension(v->x_display, &shape_event, &shape_error)) return 0;
        v->egl_display = eglGetPlatformDisplay(EGL_PLATFORM_X11_KHR, v->x_display, NULL);
    } else {
        v->egl_display = eglGetPlatformDisplay(EGL_PLATFORM_WAYLAND_KHR, v->display, NULL);
    }
    EGLint major, minor;
    if (v->egl_display == EGL_NO_DISPLAY || !eglInitialize(v->egl_display, &major, &minor)) return 0;
    if (!eglBindAPI(EGL_OPENGL_ES_API)) return 0;
    const EGLint opaque_attributes[] = {
        EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
        EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 0, EGL_NONE
    };
    const EGLint alpha_attributes[] = {
        EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
        EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8, EGL_NONE
    };
    EGLConfig config;
    EGLint count = 0, visual_id;
    if (!eglChooseConfig(v->egl_display, opaque_attributes, &config, 1, &count) || count < 1) {
        if (v->x11 || !eglChooseConfig(v->egl_display, alpha_attributes, &config, 1, &count) || count < 1)
            return 0;
    }
    if (v->x11) {
        if (!eglGetConfigAttrib(v->egl_display, config, EGL_NATIVE_VISUAL_ID, &visual_id)) return 0;
        XVisualInfo wanted = { .visualid = visual_id, .screen = XScreenNumberOfScreen(parent_attributes.screen) };
        int matches;
        XVisualInfo *visual = XGetVisualInfo(v->x_display, VisualIDMask | VisualScreenMask, &wanted, &matches);
        if (!visual || matches < 1) { if (visual) XFree(visual); return 0; }
        v->x_colormap = XCreateColormap(v->x_display, parent_attributes.root, visual->visual, AllocNone);
        if (!v->x_colormap) { XFree(visual); return 0; }
        XSetWindowAttributes child_attributes = { .colormap=v->x_colormap, .border_pixel=0, .background_pixel=0 };
        v->x_child = XCreateWindow(v->x_display, v->x_parent, 0, 0, 1, 1, 0, visual->depth,
            InputOutput, visual->visual, CWColormap | CWBorderPixel | CWBackPixel, &child_attributes);
        XFree(visual);
        if (!v->x_child) return 0;
        XShapeCombineRectangles(v->x_display, v->x_child, ShapeInput, 0, 0, NULL, 0, ShapeSet, Unsorted);
        int n = -1, order;
        XRectangle *input = XShapeGetRectangles(v->x_display, v->x_child, ShapeInput, &n, &order);
        if (input) XFree(input);
        if (n != 0) return 0;
    }
    const EGLint context_attributes[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
    v->context = eglCreateContext(v->egl_display, config, EGL_NO_CONTEXT, context_attributes);
    v->egl_surface = eglCreateWindowSurface(v->egl_display, config,
        v->x11 ? (EGLNativeWindowType)v->x_child : (EGLNativeWindowType)v->window, NULL);
    return v->context != EGL_NO_CONTEXT && v->egl_surface != EGL_NO_SURFACE;
}

/* The actor owns notify_fd until video_stop joins this worker. Wake only on
   status changes, never once per frame. The nonblocking eventfd coalesces them. */
static void set_status(struct video *v, int status) {
    int prev = __atomic_exchange_n(&v->status, status, __ATOMIC_RELEASE);
    if (prev != status) {
        uint64_t one = 1;
        while (write(v->notify_fd, &one, sizeof(one)) < 0 && errno == EINTR) {}
    }
}

static int can_open_render_node(void) {
    glob_t nodes = {0};
    int available = 0;
    if (glob("/dev/dri/renderD[0-9]*", 0, NULL, &nodes) == 0) {
        for (size_t i = 0; i < nodes.gl_pathc && !available; i++) {
            int fd = open(nodes.gl_pathv[i], O_RDWR | O_CLOEXEC | O_NONBLOCK);
            if (fd < 0) continue;
            struct stat st;
            available = fstat(fd, &st) == 0 && S_ISCHR(st.st_mode);
            close(fd);
        }
    }
    globfree(&nodes);
    return available;
}

static void *render_worker(void *data) {
    struct video *v = data;
    mpv_render_context *render = NULL;
    GLuint dim_program = 0;
    int status = -1, mapped = 0;
    void *mpv_lib = dlopen("libmpv.so.2", RTLD_LAZY | RTLD_LOCAL);
    int (*fn_set_option_string)(mpv_handle *, const char *, const char *) = NULL;
    int (*fn_render_context_create)(mpv_render_context **, mpv_handle *, mpv_render_param *) = NULL;
    void (*fn_render_context_set_update_callback)(mpv_render_context *, mpv_render_update_fn, void *) = NULL;
    uint64_t (*fn_render_context_update)(mpv_render_context *) = NULL;
    int (*fn_render_context_render)(mpv_render_context *, mpv_render_param *) = NULL;
    void (*fn_render_context_report_swap)(mpv_render_context *) = NULL;
    void (*fn_render_context_free)(mpv_render_context *) = NULL;
    if (!mpv_lib) goto done;
    void *sym;
    sym = dlsym(mpv_lib, "mpv_set_option_string");
    memcpy(&fn_set_option_string, &sym, sizeof(fn_set_option_string));
    sym = dlsym(mpv_lib, "mpv_render_context_create");
    memcpy(&fn_render_context_create, &sym, sizeof(fn_render_context_create));
    sym = dlsym(mpv_lib, "mpv_render_context_set_update_callback");
    memcpy(&fn_render_context_set_update_callback, &sym, sizeof(fn_render_context_set_update_callback));
    sym = dlsym(mpv_lib, "mpv_render_context_update");
    memcpy(&fn_render_context_update, &sym, sizeof(fn_render_context_update));
    sym = dlsym(mpv_lib, "mpv_render_context_render");
    memcpy(&fn_render_context_render, &sym, sizeof(fn_render_context_render));
    sym = dlsym(mpv_lib, "mpv_render_context_report_swap");
    memcpy(&fn_render_context_report_swap, &sym, sizeof(fn_render_context_report_swap));
    sym = dlsym(mpv_lib, "mpv_render_context_free");
    memcpy(&fn_render_context_free, &sym, sizeof(fn_render_context_free));
    if (!fn_set_option_string || !fn_render_context_create ||
        !fn_render_context_set_update_callback || !fn_render_context_update ||
        !fn_render_context_render || !fn_render_context_report_swap ||
        !fn_render_context_free)
        goto done;
    if (!initialize_egl(v)) goto done;
    eglBindAPI(EGL_OPENGL_ES_API);
    if (!eglMakeCurrent(v->egl_display, v->egl_surface, v->egl_surface, v->context)) goto done;
    eglSwapInterval(v->egl_display, 0);
    int cuda_interop = 0;
    if (!v->x11) {
        if (!can_open_render_node()) {
            /* libmpv probes interop even with hwdec=no. Without a render node,
               libva's Wayland probe can crash. */
            if (fn_set_option_string(v->core, "gpu-hwdec-interop", "no") < 0 ||
                fn_set_option_string(v->core, "hwdec", "no") < 0)
                goto done;
        } else {
            /* Probing every backend on NVIDIA stalls each reopen. Select by
               the current GL context, since a laptop may also have a Mesa GPU.
               hwdec stays on auto-safe for decoder and software fallback. */
            const char *vendor = (const char *)glGetString(GL_VENDOR);
            int nvidia = vendor && !strcmp(vendor, "NVIDIA Corporation");
            int result = fn_set_option_string(v->core, "gpu-hwdec-interop", nvidia ? "cuda" : "auto");
            cuda_interop = nvidia && result >= 0;
        }
    }
    mpv_opengl_init_params gl = {get_proc_address, NULL};
    int advanced = 1;
    mpv_render_param init[] = {
        {MPV_RENDER_PARAM_API_TYPE, MPV_RENDER_API_TYPE_OPENGL},
        {MPV_RENDER_PARAM_OPENGL_INIT_PARAMS, &gl},
        {v->x_display ? MPV_RENDER_PARAM_X11_DISPLAY : MPV_RENDER_PARAM_WL_DISPLAY,
         v->x_display ? (void *)v->x_display : (void *)v->display},
        {MPV_RENDER_PARAM_ADVANCED_CONTROL, &advanced},
        {MPV_RENDER_PARAM_INVALID, NULL}
    };
    int error = fn_render_context_create(&render, v->core, init);
    if (error < 0 && cuda_interop &&
        fn_set_option_string(v->core, "gpu-hwdec-interop", "auto") >= 0)
        error = fn_render_context_create(&render, v->core, init);
    if (error < 0) {
        goto done;
    }
    fn_render_context_set_update_callback(render, wake_worker, v);
    set_status(v, 1);
    for (;;) {
        pthread_mutex_lock(&v->mutex);
        while (!v->wake && !v->geometry_dirty && !v->stop)
            pthread_cond_wait(&v->condition, &v->mutex);
        int stop = v->stop, dirty = v->geometry_dirty, hidden = v->hidden, dimmed = v->dimmed;
        int width = v->pixel_width, height = v->pixel_height;
        int logical_width = v->width, logical_height = v->height;
        int x = v->x, y = v->y;
        XRectangle cutouts[VIDEO_CUTOUTS];
        int cutout_count = v->cutout_count;
        memcpy(cutouts, v->cutouts, sizeof(cutouts));
        v->wake = 0;
        v->geometry_dirty = 0;
        pthread_mutex_unlock(&v->mutex);
        if (stop) { status = 3; break; }
        if (width < 1 || height < 1) continue;
        if (dirty && !hidden) {
            if (v->x_display) {
                XMoveResizeWindow(v->x_display, v->x_child, x, y, width, height);
                if (cutout_count) {
                    XRectangle whole = { 0, 0, width, height };
                    XShapeCombineRectangles(v->x_display, v->x_child, ShapeBounding, 0, 0,
                        &whole, 1, ShapeSet, Unsorted);
                    XShapeCombineRectangles(v->x_display, v->x_child, ShapeBounding, -x, -y,
                        cutouts, cutout_count, ShapeSubtract, Unsorted);
                } else {
                    XShapeCombineMask(v->x_display, v->x_child, ShapeBounding, 0, 0, None, ShapeSet);
                }
                if (!mapped) { XMapWindow(v->x_display, v->x_child); mapped = 1; }
                XFlush(v->x_display);
                // Mesa's software X11 surface can keep the old drawable size
                // until EGL queries it, leaving the frame clipped after resize.
                if (!eglQuerySurface(v->egl_display, v->egl_surface, EGL_WIDTH, &width) ||
                    !eglQuerySurface(v->egl_display, v->egl_surface, EGL_HEIGHT, &height)) {
                    status = -3;
                    break;
                }
            } else {
                wl_egl_window_resize(v->window, width, height, 0, 0);
                wp_viewport_set_destination(v->viewport, logical_width, logical_height);
                struct wl_region *opaque = wl_compositor_create_region(v->compositor);
                if (opaque) {
                    wl_region_add(opaque, 0, 0, logical_width, logical_height);
                    wl_surface_set_opaque_region(v->surface, opaque);
                    wl_region_destroy(opaque);
                }
            }
        }
        uint64_t flags = fn_render_context_update(render);
        if (dirty || (flags & MPV_RENDER_UPDATE_FRAME)) {
            mpv_opengl_fbo fbo = {0, width, height, 0};
            int flip = 1;
            mpv_render_param params[] = {
                {MPV_RENDER_PARAM_OPENGL_FBO, &fbo},
                {MPV_RENDER_PARAM_FLIP_Y, &flip},
                {MPV_RENDER_PARAM_SKIP_RENDERING, &hidden},
                {MPV_RENDER_PARAM_INVALID, NULL}
            };
            error = fn_render_context_render(render, params);
            if (error < 0) { status = -2; break; }
            if (!hidden && dimmed && !draw_dim(&dim_program, width, height)) { status = -2; break; }
            if (!hidden && !eglSwapBuffers(v->egl_display, v->egl_surface)) { status = -3; break; }
            /* mpv expects the timing report even for skipped frames. */
            fn_render_context_report_swap(render);
            if (hidden) continue;
            set_status(v, 2);
            if (v->x_display) {
                XFlush(v->x_display);
            } else {
                if (wl_display_dispatch_queue_pending(v->display, v->queue) < 0) {
                    status = -4;
                    break;
                }
                wl_display_flush(v->display);
            }
        }
    }
done:
    if (dim_program) glDeleteProgram(dim_program);
    if (render) {
        fn_render_context_set_update_callback(render, NULL, NULL);
        fn_render_context_free(render);
    }
    if (v->egl_display != EGL_NO_DISPLAY)
        eglMakeCurrent(v->egl_display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    if (mpv_lib) dlclose(mpv_lib);
    set_status(v, status);
    return NULL;
}

int video_start(struct video *v, mpv_handle *core, int notify_fd) {
    if (v->started) return 0;
    v->core = core;
    v->notify_fd = notify_fd;
    v->wake = 1;
    v->geometry_dirty = 1;
    __atomic_store_n(&v->status, 0, __ATOMIC_RELEASE);
    v->stop = 0;
    v->started = pthread_create(&v->worker, NULL, render_worker, v) == 0;
    if (!v->started) {
        __atomic_store_n(&v->status, -1, __ATOMIC_RELEASE);
        return 0;
    }
    /* Renderer initialization can take hundreds of milliseconds. The actor/UI
       observes video_status instead of waiting for EGL/mpv initialization. */
    return 1;
}

/* Zero before start, one before the first swap, two after it, three after stop. */
int video_status(struct video *v) {
    return __atomic_load_n(&v->status, __ATOMIC_ACQUIRE);
}
