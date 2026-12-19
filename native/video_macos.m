/* macOS video: the macOS counterpart of video.c, with the same interface.
   A view sits below GPUI's view in the window's content view, like the Wayland
   subsurface, so the app's menus and dialogs draw over it. A worker thread renders
   mpv into IOSurfaces with an offscreen OpenGL context and shows each one as the
   view's layer contents, so AppKit never calls back into the renderer.
   Built without ARC: the struct holds its views with manual retains. */
#define GL_SILENCE_DEPRECATION
#import <Cocoa/Cocoa.h>
#import <QuartzCore/QuartzCore.h>
#include <IOSurface/IOSurface.h>
#include <OpenGL/OpenGL.h>
#include <OpenGL/CGLIOSurface.h>
#include <OpenGL/gl3.h>
#include <mpv/client.h>
#include <mpv/render_gl.h>
#include <dlfcn.h>
#include <errno.h>
#include <math.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* The window server can still be compositing the last surface or two shown. */
#define BUFFERS 3

/* Clicks reach GPUI's view above, never the video. */
@interface YTMVideoView : NSView
@end
@implementation YTMVideoView
- (NSView *)hitTest:(NSPoint)point {
    (void)point;
    return nil;
}
@end

struct video {
    NSView *app_view;
    YTMVideoView *view;
    CALayer *layer;
    pthread_mutex_t mutex;
    pthread_cond_t condition;
    pthread_t worker;
    int started, stop, status, wake, geometry_dirty, notify_fd;
    int hidden;
    int x, y, width, height, pixel_width, pixel_height;
    int logical_width, logical_height, source_width, source_height;
    mpv_handle *core;
};

/* Main thread only: the view's place in the window. Returns its logical bounds. */
static NSRect place_view(struct video *v) {
    NSRect rect = [v->app_view convertRectFromBacking:NSMakeRect(v->x, v->y, v->width, v->height)];
    if (![v->app_view isFlipped])
        rect.origin.y = NSHeight([v->app_view bounds]) - NSMaxY(rect);
    NSRect frame = [v->app_view convertRect:rect toView:[v->view superview]];
    if (!NSEqualRects(frame, [v->view frame])) {
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        [v->view setFrame:frame];
        [CATransaction commit];
    }
    return rect;
}

struct video *video_create(void *app_view) {
    if (![NSThread isMainThread]) return NULL;
    NSView *parent = (NSView *)app_view;
    NSView *container = [parent superview];
    if (!container) return NULL;
    struct video *v = calloc(1, sizeof(*v));
    if (!v) return NULL;
    pthread_mutex_init(&v->mutex, NULL);
    pthread_cond_init(&v->condition, NULL);
    v->app_view = [parent retain];
    v->layer = [[CALayer alloc] init];
    v->layer.contentsGravity = kCAGravityResize;
    v->layer.opaque = YES;
    v->view = [[YTMVideoView alloc] initWithFrame:NSZeroRect];
    [v->view setLayer:v->layer];
    [v->view setWantsLayer:YES];
    [container addSubview:v->view positioned:NSWindowBelow relativeTo:parent];
    return v;
}

/* Main thread: `x`, `y`, `width` and `height` are backing pixels from the top
   left of GPUI's view, and the pixel sizes are the frame's. */
int video_resize(struct video *v, int x, int y, int width, int height, int pixel_width, int pixel_height) {
    if (width < 1 || height < 1 || pixel_width < 1 || pixel_height < 1) return 0;
    if (![NSThread isMainThread]) return 0;
    v->x = x; v->y = y; v->width = width; v->height = height;
    /* The window can move GPUI's view (fullscreen, a toolbar), so place it every time. */
    NSRect rect = place_view(v);
    int logical_width = (int)ceil(rect.size.width);
    int logical_height = (int)ceil(rect.size.height);
    if (logical_width < 1) logical_width = 1;
    if (logical_height < 1) logical_height = 1;
    if (v->pixel_width != pixel_width || v->pixel_height != pixel_height ||
        v->logical_width != logical_width || v->logical_height != logical_height) {
        pthread_mutex_lock(&v->mutex);
        v->pixel_width = pixel_width;
        v->pixel_height = pixel_height;
        v->logical_width = logical_width;
        v->logical_height = logical_height;
        v->geometry_dirty = 1;
        pthread_cond_signal(&v->condition);
        pthread_mutex_unlock(&v->mutex);
    }
    return 1;
}

void video_set_source_size(struct video *v, int width, int height) {
    if (width < 0) width = 0;
    if (height < 0) height = 0;
    pthread_mutex_lock(&v->mutex);
    if (v->source_width != width || v->source_height != height) {
        v->source_width = width;
        v->source_height = height;
        if (!v->hidden) {
            v->geometry_dirty = 1;
            pthread_cond_signal(&v->condition);
        }
    }
    pthread_mutex_unlock(&v->mutex);
}

void video_set_hidden(struct video *v, int hidden) {
    hidden = hidden != 0;
    pthread_mutex_lock(&v->mutex);
    if (v->hidden != hidden) {
        v->hidden = hidden;
        /* Wake both when shown (redraw even a paused frame) and when hidden
           (release backing IOSurfaces promptly). */
        v->geometry_dirty = 1;
        pthread_cond_signal(&v->condition);
    }
    pthread_mutex_unlock(&v->mutex);
}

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

/* Cleanup runs in the background; views leave the window on the main thread. */
void video_destroy(struct video *v) {
    if (!v) return;
    video_stop(v);
    NSView *view = v->view, *app_view = v->app_view;
    CALayer *layer = v->layer;
    void (^remove)(void) = ^{
        [view removeFromSuperview];
        [view release];
        [layer release];
        [app_view release];
    };
    if ([NSThread isMainThread]) remove();
    else dispatch_async(dispatch_get_main_queue(), remove);
    pthread_cond_destroy(&v->condition);
    pthread_mutex_destroy(&v->mutex);
    free(v);
}

static void wake_worker(void *data) {
    struct video *v = data;
    pthread_mutex_lock(&v->mutex);
    v->wake = 1;
    pthread_cond_signal(&v->condition);
    pthread_mutex_unlock(&v->mutex);
}

/* On Apple Silicon, AppleMetalOpenGLRenderer flushes and submits a separate
   Metal command buffer on every glBeginQuery/glEndQuery. mpv treats OpenGL 3.3
   query entry points as required at init, but only uses them for per-pass GPU
   timings that the app never reads, so stub them out to keep each frame in a
   single command buffer. */
static void noop_gen_queries(GLsizei n, GLuint *ids) {
    if (!ids) return;
    for (GLsizei i = 0; i < n; i++) ids[i] = (GLuint)(i + 1);
}
static void noop_delete_queries(GLsizei n, const GLuint *ids) { (void)n; (void)ids; }
static void noop_begin_query(GLenum target, GLuint id) { (void)target; (void)id; }
static void noop_end_query(GLenum target) { (void)target; }
static void noop_query_counter(GLuint id, GLenum target) { (void)id; (void)target; }
static GLboolean noop_is_query(GLuint id) { return id != 0 ? GL_TRUE : GL_FALSE; }
static void noop_get_query_iv(GLuint id, GLenum pname, GLint *params) {
    (void)id;
    if (params) *params = (pname == GL_QUERY_RESULT_AVAILABLE) ? 1 : 0;
}
static void noop_get_query_uiv(GLuint id, GLenum pname, GLuint *params) {
    (void)id;
    if (params) *params = (pname == GL_QUERY_RESULT_AVAILABLE) ? 1 : 0;
}
static void noop_get_query_i64v(GLuint id, GLenum pname, GLint64 *params) {
    (void)id;
    if (params) *params = (pname == GL_QUERY_RESULT_AVAILABLE) ? 1 : 0;
}
static void noop_get_query_ui64v(GLuint id, GLenum pname, GLuint64 *params) {
    (void)id;
    if (params) *params = (pname == GL_QUERY_RESULT_AVAILABLE) ? 1 : 0;
}

static void *timer_query_stub(const char *name) {
    if (strcmp(name, "glGenQueries") == 0 || strcmp(name, "glGenQueriesEXT") == 0)
        return (void *)noop_gen_queries;
    if (strcmp(name, "glDeleteQueries") == 0 || strcmp(name, "glDeleteQueriesEXT") == 0)
        return (void *)noop_delete_queries;
    if (strcmp(name, "glBeginQuery") == 0 || strcmp(name, "glBeginQueryEXT") == 0)
        return (void *)noop_begin_query;
    if (strcmp(name, "glEndQuery") == 0 || strcmp(name, "glEndQueryEXT") == 0)
        return (void *)noop_end_query;
    if (strcmp(name, "glQueryCounter") == 0 || strcmp(name, "glQueryCounterEXT") == 0)
        return (void *)noop_query_counter;
    if (strcmp(name, "glIsQuery") == 0 || strcmp(name, "glIsQueryEXT") == 0)
        return (void *)noop_is_query;
    if (strcmp(name, "glGetQueryObjectiv") == 0 || strcmp(name, "glGetQueryObjectivEXT") == 0)
        return (void *)noop_get_query_iv;
    if (strcmp(name, "glGetQueryObjectuiv") == 0 || strcmp(name, "glGetQueryObjectuivEXT") == 0)
        return (void *)noop_get_query_uiv;
    if (strcmp(name, "glGetQueryObjecti64v") == 0 || strcmp(name, "glGetQueryObjecti64vEXT") == 0)
        return (void *)noop_get_query_i64v;
    if (strcmp(name, "glGetQueryObjectui64v") == 0 || strcmp(name, "glGetQueryObjectui64vEXT") == 0)
        return (void *)noop_get_query_ui64v;
    return NULL;
}

static void *get_proc_address(void *context, const char *name) {
    (void)context;
    void *stub = timer_query_stub(name);
    if (stub) return stub;
    static void *opengl;
    if (!opengl) opengl = dlopen("/System/Library/Frameworks/OpenGL.framework/OpenGL", RTLD_LAZY | RTLD_LOCAL);
    return opengl ? dlsym(opengl, name) : NULL;
}

/* Cap the backing IOSurface to the pixels the source video or logical view
   actually needs, preserving the view's aspect ratio so Core Animation's
   hardware compositor scales it up to Retina without extra FBO memory or fill. */
void video_backing_size(int pixel_w, int pixel_h, int logical_w, int logical_h,
                        int source_w, int source_h, int *out_w, int *out_h) {
    if (pixel_w < 1) pixel_w = 1;
    if (pixel_h < 1) pixel_h = 1;
    if (logical_w < 1 || logical_w > pixel_w) logical_w = pixel_w;
    if (logical_h < 1 || logical_h > pixel_h) logical_h = pixel_h;
    if (pixel_w <= logical_w && pixel_h <= logical_h) {
        *out_w = pixel_w;
        *out_h = pixel_h;
        return;
    }
    double scale_w = (double)logical_w / (double)pixel_w;
    double scale_h = (double)logical_h / (double)pixel_h;
    double min_scale = scale_w > scale_h ? scale_w : scale_h;
    double target_scale = min_scale;
    if (source_w > 0 && source_h > 0) {
        double fit_w = (double)pixel_w / (double)source_w;
        double fit_h = (double)pixel_h / (double)source_h;
        double fit = fit_w < fit_h ? fit_w : fit_h;
        double video_scale = fit > 1.0 ? (1.0 / fit) : 1.0;
        if (video_scale > target_scale) target_scale = video_scale;
    }
    if (target_scale > 1.0) target_scale = 1.0;
    int w = (int)lround((double)pixel_w * target_scale);
    int h = (int)lround((double)pixel_h * target_scale);
    if (w < 1) w = 1;
    if (h < 1) h = 1;
    if (w > pixel_w) w = pixel_w;
    if (h > pixel_h) h = pixel_h;
    *out_w = w;
    *out_h = h;
}

static void clear_layer_contents(CALayer *layer) {
    @autoreleasepool {
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        layer.contents = nil;
        [CATransaction commit];
    }
}

/* The actor owns notify_fd until video_stop joins this worker. Wake only on
   status changes, never once per frame. */
static void set_status(struct video *v, int status) {
    int prev = __atomic_exchange_n(&v->status, status, __ATOMIC_RELEASE);
    if (prev != status) {
        uint8_t one = 1;
        while (write(v->notify_fd, &one, sizeof(one)) < 0 && errno == EINTR) {}
    }
}

struct buffer {
    IOSurfaceRef surface;
    GLuint texture, framebuffer;
};

static void release_buffers(struct buffer *buffers) {
    for (int i = 0; i < BUFFERS; i++) {
        if (buffers[i].framebuffer) glDeleteFramebuffers(1, &buffers[i].framebuffer);
        if (buffers[i].texture) glDeleteTextures(1, &buffers[i].texture);
        if (buffers[i].surface) CFRelease(buffers[i].surface);
        buffers[i] = (struct buffer){0};
    }
}

static int create_buffers(CGLContextObj gl, struct buffer *buffers, int width, int height) {
    NSDictionary *properties = @{
        (id)kIOSurfaceWidth: @(width),
        (id)kIOSurfaceHeight: @(height),
        (id)kIOSurfaceBytesPerElement: @4,
        (id)kIOSurfacePixelFormat: @((uint32_t)'BGRA'),
    };
    for (int i = 0; i < BUFFERS; i++) {
        struct buffer *b = &buffers[i];
        b->surface = IOSurfaceCreate((CFDictionaryRef)properties);
        if (!b->surface) return 0;
        glGenTextures(1, &b->texture);
        glBindTexture(GL_TEXTURE_RECTANGLE, b->texture);
        if (CGLTexImageIOSurface2D(gl, GL_TEXTURE_RECTANGLE, GL_RGBA8, width, height,
                GL_BGRA, GL_UNSIGNED_INT_8_8_8_8_REV, b->surface, 0) != kCGLNoError) return 0;
        glGenFramebuffers(1, &b->framebuffer);
        glBindFramebuffer(GL_FRAMEBUFFER, b->framebuffer);
        glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_RECTANGLE, b->texture, 0);
        if (glCheckFramebufferStatus(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE) return 0;
    }
    glBindTexture(GL_TEXTURE_RECTANGLE, 0);
    glBindFramebuffer(GL_FRAMEBUFFER, 0);
    return 1;
}

static void *render_worker(void *data) {
    struct video *v = data;
    CGLContextObj gl = NULL;
    mpv_render_context *render = NULL;
    struct buffer buffers[BUFFERS] = {{0}};
    int status = -1, next = 0, buffer_width = 0, buffer_height = 0;
    CGLPixelFormatAttribute attributes[] = {
        kCGLPFAOpenGLProfile, (CGLPixelFormatAttribute)kCGLOGLPVersion_3_2_Core,
        kCGLPFAAccelerated, kCGLPFAAllowOfflineRenderers, 0
    };
    CGLPixelFormatObj format = NULL;
    GLint formats = 0;
    if (CGLChoosePixelFormat(attributes, &format, &formats) != kCGLNoError || !format) goto done;
    CGLError created = CGLCreateContext(format, NULL, &gl);
    CGLReleasePixelFormat(format);
    if (created != kCGLNoError || !gl || CGLSetCurrentContext(gl) != kCGLNoError) goto done;
    mpv_opengl_init_params init_gl = {get_proc_address, NULL};
    int advanced = 1;
    mpv_render_param init[] = {
        {MPV_RENDER_PARAM_API_TYPE, MPV_RENDER_API_TYPE_OPENGL},
        {MPV_RENDER_PARAM_OPENGL_INIT_PARAMS, &init_gl},
        {MPV_RENDER_PARAM_ADVANCED_CONTROL, &advanced},
        {MPV_RENDER_PARAM_INVALID, NULL}
    };
    if (mpv_render_context_create(&render, v->core, init) < 0) goto done;
    mpv_render_context_set_update_callback(render, wake_worker, v);
    set_status(v, 1);
    for (;;) {
        pthread_mutex_lock(&v->mutex);
        while (!v->wake && !v->geometry_dirty && !v->stop)
            pthread_cond_wait(&v->condition, &v->mutex);
        int stop = v->stop, dirty = v->geometry_dirty, hidden = v->hidden;
        int pixel_width = v->pixel_width, pixel_height = v->pixel_height;
        int logical_width = v->logical_width, logical_height = v->logical_height;
        int source_width = v->source_width, source_height = v->source_height;
        v->wake = 0;
        v->geometry_dirty = 0;
        pthread_mutex_unlock(&v->mutex);
        if (stop) { status = 3; break; }
        if (hidden) {
            if (buffer_width != 0 || buffer_height != 0) {
                clear_layer_contents(v->layer);
                release_buffers(buffers);
                buffer_width = buffer_height = 0;
                glFlush();
            }
            uint64_t flags = mpv_render_context_update(render);
            if (!(flags & MPV_RENDER_UPDATE_FRAME)) continue;
            mpv_render_param skip[] = {
                {MPV_RENDER_PARAM_SKIP_RENDERING, &hidden},
                {MPV_RENDER_PARAM_INVALID, NULL}
            };
            if (mpv_render_context_render(render, skip) < 0) { status = -2; break; }
            /* Keep mpv's playback clock running without drawing or publishing a surface. */
            mpv_render_context_report_swap(render);
            continue;
        }
        if (pixel_width < 1 || pixel_height < 1) {
            mpv_render_context_update(render);
            continue;
        }
        uint64_t flags = mpv_render_context_update(render);
        if (!dirty && !(flags & MPV_RENDER_UPDATE_FRAME)) continue;
        int width = 0, height = 0;
        video_backing_size(pixel_width, pixel_height, logical_width, logical_height,
                           source_width, source_height, &width, &height);
        if (width != buffer_width || height != buffer_height) {
            release_buffers(buffers);
            buffer_width = buffer_height = 0;
            int ok;
            @autoreleasepool { ok = create_buffers(gl, buffers, width, height); }
            if (!ok) { status = -3; break; }
            buffer_width = width;
            buffer_height = height;
        }
        /* Skip surfaces the window server is still reading. */
        for (int i = 0; i < BUFFERS && IOSurfaceIsInUse(buffers[next].surface); i++)
            next = (next + 1) % BUFFERS;
        struct buffer *b = &buffers[next];
        next = (next + 1) % BUFFERS;
        mpv_opengl_fbo fbo = {b->framebuffer, width, height, GL_RGBA8};
        mpv_render_param params[] = {
            {MPV_RENDER_PARAM_OPENGL_FBO, &fbo},
            {MPV_RENDER_PARAM_INVALID, NULL}
        };
        if (mpv_render_context_render(render, params) < 0) { status = -2; break; }
        glFlush();
        @autoreleasepool {
            [CATransaction begin];
            [CATransaction setDisableActions:YES];
            v->layer.contents = (id)b->surface;
            [CATransaction commit];
        }
        mpv_render_context_report_swap(render);
        set_status(v, 2);
    }
done:
    clear_layer_contents(v->layer);
    if (render) {
        mpv_render_context_set_update_callback(render, NULL, NULL);
        mpv_render_context_free(render);
    }
    if (gl) {
        release_buffers(buffers);
        CGLSetCurrentContext(NULL);
        CGLReleaseContext(gl);
    }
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
    return 1;
}

/* Zero before start, one before the first frame, two after it, three after stop. */
int video_status(struct video *v) {
    return __atomic_load_n(&v->status, __ATOMIC_ACQUIRE);
}
