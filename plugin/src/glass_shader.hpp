#pragma once

#include <GLES3/gl3.h>
#include <glm/mat4x4.hpp>

#include <wayfire/geometry.hpp>
#include <wayfire/opengl.hpp>
#include <wayfire/region.hpp>
#include <wayfire/render.hpp>

#include "surface_matcher.hpp"

namespace wf::liquid_glass
{
/**
 * Compiles and executes the Liquid Glass optical composite shader
 * (analytical rounded-box SDF, normal lens refraction, RGB chromatic dispersion,
 * Fresnel specular rim, vibrancy lift, and premultiplied foreground blending).
 */
class glass_shader_t
{
  public:
    glass_shader_t() = default;
    ~glass_shader_t();

    glass_shader_t(const glass_shader_t&) = delete;
    glass_shader_t& operator =(const glass_shader_t&) = delete;

    void release_resources();

    /**
     * Render the Liquid Glass surface onto @target inside an active GLES subpass.
     *
     * @param target         Destination framebuffer/render target.
     * @param view_bbox      Full logical bounding box of the view in target coords.
     * @param fg_tex         Foreground surface texture (RGBA / RGBX / EXTERNAL).
     * @param bg_tex_id      Blurred background RGBA GL_TEXTURE_2D from kawase_blur_t.
     * @param copied_fb_box  Framebuffer pixel box covered by @bg_tex_id.
     * @param params         Optical & geometric glass parameters.
     */
    void render(const wf::render_target_t& target,
        const wf::geometry_t& view_bbox,
        const wf::regionf_t& damage,
        const wf::gles_texture_t& fg_tex,
        GLuint bg_tex_id,
        const wlr_box& copied_fb_box,
        const glass_surface_params_t& params);

  private:
    bool ensure_program();

    OpenGL::program_t program;
    bool program_ready = false;
};
}
