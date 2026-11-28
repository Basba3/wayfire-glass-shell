#pragma once

#include <array>
#include <GLES3/gl3.h>
#include <wayfire/geometry.hpp>
#include <wayfire/render.hpp>

namespace wf::liquid_glass
{
/**
 * Multi-pass Dual-Kawase downsample + upsample background blur engine in GLES3.
 * Buffers are cached inside auxilliary_buffer_t across frames to avoid allocations
 * when the target region dimensions do not change.
 */
class kawase_blur_t
{
  public:
    static constexpr int MAX_ITERATIONS = 6;

    kawase_blur_t() = default;
    ~kawase_blur_t();

    kawase_blur_t(const kawase_blur_t&) = delete;
    kawase_blur_t& operator =(const kawase_blur_t&) = delete;

    /**
     * Calculate padding in logical pixels required around a damaged region so
     * blur/refraction sampling does not read stale pixels near edges.
     */
    static int calculate_padding(int iterations, float offset);

    /**
     * Copy @logical_region from @source into an offscreen pyramid and run
     * Dual-Kawase blur passes. Must be called inside an active GLES subpass.
     *
     * @return True if a valid blurred texture is ready for sampling.
     */
    bool prepare(const wf::render_target_t& source,
        const wf::geometry_t& logical_region,
        int iterations,
        float offset);

    /** Release cached GPU buffers and GL shader programs. */
    void release_resources();

    /** Framebuffer pixel box in @source covered by the prepared texture. */
    wlr_box get_copied_fb_box() const
    {
        return copied_fb_box;
    }

    /** GL texture ID containing the blurred background (valid when prepare() returns true). */
    GLuint get_texture_id() const
    {
        return result_tex_id;
    }

  private:
    struct program_locations_t
    {
        GLuint program = 0;
        GLint pos_attrib = -1;
        GLint halfpixel_uniform = -1;
        GLint offset_uniform = -1;
        GLint tex_uniform = -1;
    };

    bool ensure_programs();
    void run_pass(const program_locations_t& prog,
        GLuint src_tex,
        wf::auxilliary_buffer_t& dst_buf,
        wf::dimensions_t dst_size,
        float offset);

    // pyramid[0] holds the full-res copied region; pyramid[1..MAX_ITERATIONS] are halved levels.
    std::array<wf::auxilliary_buffer_t, MAX_ITERATIONS + 1> pyramid;
    std::array<wf::dimensions_t, MAX_ITERATIONS + 1> level_sizes{};

    program_locations_t down_prog{};
    program_locations_t up_prog{};
    bool programs_ready = false;

    wlr_box copied_fb_box{0, 0, 0, 0};
    GLuint result_tex_id = 0;
};
}
