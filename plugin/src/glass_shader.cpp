#include "glass_shader.hpp"

#include <algorithm>
#include <array>
#include <wayfire/util/log.hpp>

namespace wf::liquid_glass
{
namespace
{
const char *GLASS_VERT_SRC = R"(
#version 100
attribute highp vec2 a_position;
attribute highp vec2 a_fg_uv;

uniform highp mat4 u_mvp;
uniform highp vec2 u_target_fb_size;
uniform highp vec2 u_copied_fb_origin;
uniform highp vec2 u_copied_fb_size;
uniform highp vec2 u_view_origin;

varying highp vec2 v_fg_uv;
varying highp vec2 v_bg_uv;
varying highp vec2 v_local_pos;

void main() {
    highp vec4 clip = u_mvp * vec4(a_position, 0.0, 1.0);
    gl_Position = clip;

    v_fg_uv = a_fg_uv;
    v_local_pos = a_position - u_view_origin;

    highp vec2 fb_px = (clip.xy * 0.5 + 0.5) * u_target_fb_size;
    v_bg_uv = (fb_px - u_copied_fb_origin) / max(u_copied_fb_size, vec2(1.0));
}
)";

const char *GLASS_FRAG_SRC = R"(
#version 100
@builtin_ext@
precision highp float;
@builtin@

varying highp vec2 v_fg_uv;
varying highp vec2 v_bg_uv;
varying highp vec2 v_local_pos;

uniform sampler2D u_bg_tex;
uniform highp vec2 u_copied_fb_size;
uniform highp vec4 u_glass_rect;   // (x, y, width, height) in view-local logical coords
uniform highp float u_scale;
uniform highp float u_corner_radius;
uniform highp float u_refraction_strength;
uniform highp float u_ior;
uniform highp float u_dispersion;
uniform highp float u_bevel_width;
uniform highp float u_fresnel_intensity;
uniform highp float u_saturation;
uniform highp vec4 u_tint_color;

// Exact signed distance and outward unit gradient for a rounded box.
void rounded_box_sdf_and_grad(vec2 p, vec2 half_size, float r, out float dist, out vec2 grad) {
    vec2 q = abs(p) - half_size + vec2(r);
    vec2 q_pos = max(q, vec2(0.0));
    float out_len = length(q_pos);
    float in_dist = min(max(q.x, q.y), 0.0);
    dist = out_len + in_dist - r;

    vec2 s = vec2(p.x >= 0.0 ? 1.0 : -1.0, p.y >= 0.0 ? 1.0 : -1.0);
    if (out_len > 1e-4) {
        grad = s * (q_pos / out_len);
    } else if (q.x > q.y) {
        grad = vec2(s.x, 0.0);
    } else {
        grad = vec2(0.0, s.y);
    }
}

vec2 clamp_bg_uv(vec2 uv) {
    vec2 half_texel = 0.5 / max(u_copied_fb_size, vec2(1.0));
    return clamp(uv, half_texel, vec2(1.0) - half_texel);
}

void main() {
    vec4 fg = get_pixel(v_fg_uv);

    vec2 half_size = u_glass_rect.zw * 0.5;
    if (half_size.x <= 0.5 || half_size.y <= 0.5) {
        gl_FragColor = fg;
        return;
    }

    vec2 center = u_glass_rect.xy + half_size;
    float max_r = min(half_size.x, half_size.y);
    float radius = clamp(u_corner_radius, 0.0, max_r);

    float dist;
    vec2 grad;
    rounded_box_sdf_and_grad(v_local_pos - center, half_size, radius, dist, grad);

    float aa = 0.75 / max(u_scale, 1.0);
    float glass_mask = 1.0 - smoothstep(-aa, aa, dist);
    if (glass_mask <= 0.001) {
        gl_FragColor = fg;
        return;
    }

    // Curved lens rim refraction near the perimeter, flat in the interior for sharp text.
    float dist_inside = max(0.0, -dist);
    float bevel = max(1.0, u_bevel_width);
    float t = clamp(1.0 - dist_inside / bevel, 0.0, 1.0);
    float lens_profile = pow(t, 1.65);

    vec2 base_offset_px = -grad * lens_profile * u_refraction_strength * max(0.0, u_ior - 1.0) * u_scale;
    vec2 inv_copied = 1.0 / max(u_copied_fb_size, vec2(1.0));

    float bg_r = texture2D(u_bg_tex, clamp_bg_uv(v_bg_uv + base_offset_px * (1.0 - u_dispersion) * inv_copied)).r;
    float bg_g = texture2D(u_bg_tex, clamp_bg_uv(v_bg_uv + base_offset_px * inv_copied)).g;
    float bg_b = texture2D(u_bg_tex, clamp_bg_uv(v_bg_uv + base_offset_px * (1.0 + u_dispersion) * inv_copied)).b;
    vec3 bg_rgb = vec3(bg_r, bg_g, bg_b);

    // Subtle natural vibrancy + optical luminance cushion + neutral translucent tint.
    float luma = dot(bg_rgb, vec3(0.2126, 0.7152, 0.0722));
    bg_rgb = mix(vec3(luma), bg_rgb, u_saturation);
    bg_rgb = bg_rgb * 0.94 + vec3(0.022);
    bg_rgb = mix(bg_rgb, u_tint_color.rgb, u_tint_color.a);

    // Overhead studio glass sheen tapering downward for layered Tahoe depth.
    float vert_t = clamp(1.0 - (v_local_pos.y - u_glass_rect.y) / max(u_glass_rect.w, 1.0), 0.0, 1.0);
    float surface_sheen = pow(vert_t, 2.2) * 0.042 * u_fresnel_intensity;

    // Crisp 1px white Fresnel specular contour + directional key/bounce rim light + inner caustic.
    float rim_px = 1.1;
    float sharp_edge = 1.0 - smoothstep(0.0, rim_px, dist_inside);
    float rim_sheen = exp(-dist_inside / 3.4);
    float inner_shadow = smoothstep(0.0, bevel * 0.45, dist_inside) * (1.0 - smoothstep(bevel * 0.45, bevel, dist_inside));
    vec2 key_light = normalize(vec2(-0.48, -0.88));
    float dir_light = 0.44 + 0.58 * max(0.0, dot(grad, key_light)) + 0.26 * max(0.0, dot(grad, -key_light));
    float fresnel = (sharp_edge * 0.72 + rim_sheen * 0.34) * dir_light * u_fresnel_intensity;

    // Prismatic caustic sheen along curved bevel edge.
    vec3 prism_caustic = vec3(
        1.0 + u_dispersion * 0.16 * grad.x,
        1.0,
        1.0 - u_dispersion * 0.16 * grad.x
    ) * (lens_profile * 0.065 * u_fresnel_intensity);
    vec3 glass_rgb = clamp(bg_rgb + vec3(fresnel + surface_sheen - inner_shadow * 0.015) + prism_caustic, 0.0, 1.0);

    vec4 glass_premul = vec4(glass_rgb * glass_mask, glass_mask);
    gl_FragColor = fg + (1.0 - fg.a) * glass_premul;
}
)";

struct vertex_t
{
    float x, y;
    float u, v;
};
}

glass_shader_t::~glass_shader_t()
{
    release_resources();
}

void glass_shader_t::release_resources()
{
    if (!program_ready)
    {
        return;
    }

    wf::gles::run_in_context_if_gles([&]
    {
        program.free_resources();
        program_ready = false;
    });
}

bool glass_shader_t::ensure_program()
{
    if (program_ready)
    {
        return true;
    }

    program.compile(GLASS_VERT_SRC, GLASS_FRAG_SRC);
    if (program.get_program_id(wf::TEXTURE_TYPE_RGBA) == 0)
    {
        LOGE("liquid-glass: failed to compile Liquid Glass shader program");
        return false;
    }

    program_ready = true;
    return true;
}

void glass_shader_t::render(const wf::render_target_t& target,
    const wf::geometry_t& view_bbox,
    const wf::regionf_t& damage,
    const wf::gles_texture_t& fg_tex,
    GLuint bg_tex_id,
    const wlr_box& copied_fb_box,
    const glass_surface_params_t& params)
{
    if (!ensure_program())
    {
        return;
    }

    wf::gles::bind_render_buffer(target);
    const wf::dimensions_t target_dims = target.get_size();
    GL_CALL(glViewport(0, 0, target_dims.width, target_dims.height));

    program.use(fg_tex.type);
    program.set_active_texture(fg_tex);

    GL_CALL(glActiveTexture(GL_TEXTURE1));
    GL_CALL(glBindTexture(GL_TEXTURE_2D, bg_tex_id));
    GL_CALL(glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR));
    GL_CALL(glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR));
    GL_CALL(glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE));
    GL_CALL(glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE));
    program.uniform1i("u_bg_tex", 1);

    const glm::mat4 mvp = wf::gles::render_target_orthographic_projection(target);
    program.uniformMatrix4f("u_mvp", mvp);
    program.uniform2f("u_target_fb_size",
        static_cast<float>(std::max(1, target_dims.width)),
        static_cast<float>(std::max(1, target_dims.height)));
    program.uniform2f("u_copied_fb_origin",
        static_cast<float>(copied_fb_box.x),
        static_cast<float>(copied_fb_box.y));
    program.uniform2f("u_copied_fb_size",
        static_cast<float>(std::max(1, copied_fb_box.width)),
        static_cast<float>(std::max(1, copied_fb_box.height)));
    program.uniform2f("u_view_origin",
        static_cast<float>(view_bbox.x),
        static_cast<float>(view_bbox.y));

    const wf::geometry_t glass_rect = params.has_custom_region
        ? params.local_region
        : wf::geometry_t{0.0, 0.0, view_bbox.width, view_bbox.height};

    program.uniform4f("u_glass_rect", glm::vec4(
        static_cast<float>(glass_rect.x),
        static_cast<float>(glass_rect.y),
        static_cast<float>(glass_rect.width),
        static_cast<float>(glass_rect.height)));

    program.uniform1f("u_scale", std::max(1.0f, target.scale));
    program.uniform1f("u_corner_radius", params.corner_radius);
    program.uniform1f("u_refraction_strength", params.refraction_strength);
    program.uniform1f("u_ior", params.ior);
    program.uniform1f("u_dispersion", params.dispersion);
    program.uniform1f("u_bevel_width", params.bevel_width);
    program.uniform1f("u_fresnel_intensity", params.fresnel_intensity);
    program.uniform1f("u_saturation", params.saturation);
    program.uniform4f("u_tint_color", params.tint_color);

    const float x1 = static_cast<float>(view_bbox.x);
    const float y1 = static_cast<float>(view_bbox.y);
    const float x2 = static_cast<float>(view_bbox.x + view_bbox.width);
    const float y2 = static_cast<float>(view_bbox.y + view_bbox.height);

    const std::array<vertex_t, 4> verts = {{
        {x1, y1, 0.0f, 1.0f},
        {x2, y1, 1.0f, 1.0f},
        {x1, y2, 0.0f, 0.0f},
        {x2, y2, 1.0f, 0.0f},
    }};

    GL_CALL(glBindBuffer(GL_ARRAY_BUFFER, 0));
    program.attrib_pointer("a_position", 2, sizeof(vertex_t), &verts[0].x);
    program.attrib_pointer("a_fg_uv", 2, sizeof(vertex_t), &verts[0].u);

    GL_CALL(glEnable(GL_BLEND));
    GL_CALL(glBlendFunc(GL_ONE, GL_ONE_MINUS_SRC_ALPHA));

    const GLboolean had_scissor = glIsEnabled(GL_SCISSOR_TEST);
    wf::gles::for_each_scissor_rect(target, damage, [&]
    {
        GL_CALL(glDrawArrays(GL_TRIANGLE_STRIP, 0, 4));
    });
    if (!had_scissor)
    {
        GL_CALL(glDisable(GL_SCISSOR_TEST));
    }

    program.deactivate();
    GL_CALL(glActiveTexture(GL_TEXTURE1));
    GL_CALL(glBindTexture(GL_TEXTURE_2D, 0));
    GL_CALL(glActiveTexture(GL_TEXTURE0));
}
}
