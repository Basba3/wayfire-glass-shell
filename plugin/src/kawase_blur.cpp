#include "kawase_blur.hpp"

#include <algorithm>
#include <cmath>
#include <wayfire/opengl.hpp>
#include <wayfire/util/log.hpp>

namespace wf::liquid_glass
{
namespace
{
const char *KAWASE_VERT_SRC = R"(
#version 100
attribute highp vec2 a_position;
varying highp vec2 v_uv;
void main() {
    gl_Position = vec4(a_position, 0.0, 1.0);
    v_uv = a_position * 0.5 + 0.5;
}
)";

const char *KAWASE_DOWN_FRAG_SRC = R"(
#version 100
precision highp float;
varying highp vec2 v_uv;
uniform sampler2D u_tex;
uniform highp vec2 u_halfpixel;
uniform highp float u_offset;

void main() {
    vec2 hp = u_halfpixel * u_offset;
    vec4 sum = texture2D(u_tex, v_uv) * 4.0;
    sum += texture2D(u_tex, v_uv - hp);
    sum += texture2D(u_tex, v_uv + hp);
    sum += texture2D(u_tex, v_uv + vec2(hp.x, -hp.y));
    sum += texture2D(u_tex, v_uv + vec2(-hp.x, hp.y));
    gl_FragColor = sum / 8.0;
}
)";

const char *KAWASE_UP_FRAG_SRC = R"(
#version 100
precision highp float;
varying highp vec2 v_uv;
uniform sampler2D u_tex;
uniform highp vec2 u_halfpixel;
uniform highp float u_offset;

void main() {
    vec2 hp = u_halfpixel * u_offset;
    vec4 sum = texture2D(u_tex, v_uv + vec2(-hp.x * 2.0, 0.0));
    sum += texture2D(u_tex, v_uv + vec2(-hp.x, hp.y)) * 2.0;
    sum += texture2D(u_tex, v_uv + vec2(0.0, hp.y * 2.0));
    sum += texture2D(u_tex, v_uv + vec2(hp.x, hp.y)) * 2.0;
    sum += texture2D(u_tex, v_uv + vec2(hp.x * 2.0, 0.0));
    sum += texture2D(u_tex, v_uv + vec2(hp.x, -hp.y)) * 2.0;
    sum += texture2D(u_tex, v_uv + vec2(0.0, -hp.y * 2.0));
    sum += texture2D(u_tex, v_uv + vec2(-hp.x, -hp.y)) * 2.0;
    gl_FragColor = sum / 12.0;
}
)";

constexpr float FULLSCREEN_QUAD[8] = {
    -1.0f, -1.0f,
     1.0f, -1.0f,
    -1.0f,  1.0f,
     1.0f,  1.0f,
};
}

kawase_blur_t::~kawase_blur_t()
{
    release_resources();
}

void kawase_blur_t::release_resources()
{
    wf::gles::run_in_context_if_gles([&]
    {
        if (down_prog.program != 0)
        {
            GL_CALL(glDeleteProgram(down_prog.program));
            down_prog.program = 0;
        }
        if (up_prog.program != 0)
        {
            GL_CALL(glDeleteProgram(up_prog.program));
            up_prog.program = 0;
        }
        programs_ready = false;
    });

    for (auto& buf : pyramid)
    {
        buf.free();
    }
    result_tex_id = 0;
}

int kawase_blur_t::calculate_padding(int iterations, float offset)
{
    const int clamped_iters = std::clamp(iterations, 0, MAX_ITERATIONS);
    if (clamped_iters == 0)
    {
        return 8;
    }

    // Geometric series bound of Dual-Kawase tap reach + extra margin for edge refraction.
    const float reach = offset * static_cast<float>((1 << clamped_iters) - 1) * 2.0f;
    return static_cast<int>(std::ceil(reach)) + 16;
}

bool kawase_blur_t::ensure_programs()
{
    if (programs_ready)
    {
        return true;
    }

    auto init_prog = [] (program_locations_t& out, const char *frag_src) -> bool
    {
        out.program = OpenGL::compile_program(KAWASE_VERT_SRC, frag_src);
        if (out.program == 0)
        {
            return false;
        }
        out.pos_attrib = GL_CALL(glGetAttribLocation(out.program, "a_position"));
        out.halfpixel_uniform = GL_CALL(glGetUniformLocation(out.program, "u_halfpixel"));
        out.offset_uniform = GL_CALL(glGetUniformLocation(out.program, "u_offset"));
        out.tex_uniform = GL_CALL(glGetUniformLocation(out.program, "u_tex"));
        return out.pos_attrib >= 0;
    };

    if (!init_prog(down_prog, KAWASE_DOWN_FRAG_SRC) || !init_prog(up_prog, KAWASE_UP_FRAG_SRC))
    {
        LOGE("liquid-glass: failed to compile Dual-Kawase blur shaders");
        if (down_prog.program != 0)
        {
            GL_CALL(glDeleteProgram(down_prog.program));
            down_prog.program = 0;
        }
        if (up_prog.program != 0)
        {
            GL_CALL(glDeleteProgram(up_prog.program));
            up_prog.program = 0;
        }
        return false;
    }

    programs_ready = true;
    return true;
}

void kawase_blur_t::run_pass(const program_locations_t& prog,
    GLuint src_tex,
    wf::auxilliary_buffer_t& dst_buf,
    wf::dimensions_t dst_size,
    float offset)
{
    wf::gles::bind_render_buffer(dst_buf.get_renderbuffer());
    GL_CALL(glViewport(0, 0, dst_size.width, dst_size.height));

    GL_CALL(glUseProgram(prog.program));
    GL_CALL(glActiveTexture(GL_TEXTURE0));
    GL_CALL(glBindTexture(GL_TEXTURE_2D, src_tex));
    GL_CALL(glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR));
    GL_CALL(glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR));
    GL_CALL(glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE));
    GL_CALL(glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE));

    GL_CALL(glUniform1i(prog.tex_uniform, 0));
    GL_CALL(glUniform2f(prog.halfpixel_uniform,
        0.5f / static_cast<float>(std::max(1, dst_size.width)),
        0.5f / static_cast<float>(std::max(1, dst_size.height))));
    GL_CALL(glUniform1f(prog.offset_uniform, offset));

    GL_CALL(glBindBuffer(GL_ARRAY_BUFFER, 0));
    GL_CALL(glEnableVertexAttribArray(static_cast<GLuint>(prog.pos_attrib)));
    GL_CALL(glVertexAttribPointer(static_cast<GLuint>(prog.pos_attrib), 2, GL_FLOAT, GL_FALSE, 0,
        FULLSCREEN_QUAD));
    GL_CALL(glDrawArrays(GL_TRIANGLE_STRIP, 0, 4));
    GL_CALL(glDisableVertexAttribArray(static_cast<GLuint>(prog.pos_attrib)));
    GL_CALL(glBindTexture(GL_TEXTURE_2D, 0));
}

bool kawase_blur_t::prepare(const wf::render_target_t& source,
    const wf::geometry_t& logical_region,
    int iterations,
    float offset)
{
    result_tex_id = 0;
    if (!ensure_programs())
    {
        return false;
    }

    const wf::dimensions_t src_dims = source.get_size();
    const wlr_box src_bounds{0, 0, src_dims.width, src_dims.height};
    wlr_box fb_box = source.framebuffer_box_from_geometry_box(logical_region);
    fb_box = wf::clamp(fb_box, src_bounds);

    if (fb_box.width <= 0 || fb_box.height <= 0)
    {
        return false;
    }

    copied_fb_box = fb_box;
    const wf::buffer_allocation_hints_t hints{
        .needs_alpha = true,
        .hdr_linear = (source.get_output_transfer_function() == WLR_COLOR_TRANSFER_FUNCTION_ST2084_PQ),
    };

    const wf::dimensions_t base_size{fb_box.width, fb_box.height};
    if (pyramid[0].allocate(base_size, 1.0f, hints) == wf::buffer_reallocation_result_t::FAILED)
    {
        return false;
    }
    level_sizes[0] = base_size;

    const GLuint src_fbo = wf::gles::ensure_render_buffer_fb_id(source);
    const GLuint dst_fbo = wf::gles::ensure_render_buffer_fb_id(pyramid[0].get_renderbuffer());

    // Save GL state altered by offscreen Kawase passes so the parent subpass remains clean.
    const GLboolean had_blend = glIsEnabled(GL_BLEND);
    const GLboolean had_scissor = glIsEnabled(GL_SCISSOR_TEST);
    if (had_blend)
    {
        GL_CALL(glDisable(GL_BLEND));
    }
    if (had_scissor)
    {
        GL_CALL(glDisable(GL_SCISSOR_TEST));
    }

    GL_CALL(glBindFramebuffer(GL_READ_FRAMEBUFFER, src_fbo));
    GL_CALL(glBindFramebuffer(GL_DRAW_FRAMEBUFFER, dst_fbo));
    GL_CALL(glBlitFramebuffer(
        fb_box.x, fb_box.y, fb_box.x + fb_box.width, fb_box.y + fb_box.height,
        0, 0, fb_box.width, fb_box.height,
        GL_COLOR_BUFFER_BIT, GL_LINEAR));
    GL_CALL(glBindFramebuffer(GL_READ_FRAMEBUFFER, 0));

    const int steps = std::clamp(iterations, 0, MAX_ITERATIONS);
    int actual_steps = 0;

    // Downsample pyramid: level 0 -> 1 -> ... -> steps
    for (int i = 1; i <= steps; ++i)
    {
        const wf::dimensions_t next_size{
            std::max(1, level_sizes[i - 1].width / 2),
            std::max(1, level_sizes[i - 1].height / 2),
        };
        if (pyramid[i].allocate(next_size, 1.0f, hints) == wf::buffer_reallocation_result_t::FAILED)
        {
            break;
        }
        level_sizes[i] = next_size;

        const auto src_tex = wf::gles_texture_t::from_aux(pyramid[i - 1]);
        run_pass(down_prog, src_tex.tex_id, pyramid[i], next_size, offset);
        actual_steps = i;

        if (next_size.width <= 2 && next_size.height <= 2)
        {
            break;
        }
    }

    // Upsample pyramid: actual_steps -> ... -> 0
    for (int i = actual_steps; i >= 1; --i)
    {
        const auto src_tex = wf::gles_texture_t::from_aux(pyramid[i]);
        run_pass(up_prog, src_tex.tex_id, pyramid[i - 1], level_sizes[i - 1], offset);
    }

    if (had_scissor)
    {
        GL_CALL(glEnable(GL_SCISSOR_TEST));
    }
    if (had_blend)
    {
        GL_CALL(glEnable(GL_BLEND));
    }

    result_tex_id = wf::gles_texture_t::from_aux(pyramid[0]).tex_id;
    return result_tex_id != 0;
}
}
