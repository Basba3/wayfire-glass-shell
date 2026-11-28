#pragma once

#include <functional>
#include <memory>

#include <wayfire/geometry.hpp>
#include <wayfire/output.hpp>
#include <wayfire/scene-render.hpp>
#include <wayfire/view-transform.hpp>
#include <wayfire/view.hpp>

#include "glass_shader.hpp"
#include "kawase_blur.hpp"
#include "surface_matcher.hpp"

namespace wf::liquid_glass
{
/**
 * Shared runtime configuration and hooks passed from the plugin to each transformer node.
 */
struct glass_runtime_context_t
{
    surface_matcher_t *matcher = nullptr;
    glass_shader_t *shader = nullptr;
    std::function<bool(wf::output_t*)> is_output_bypassed;
    std::function<int()> get_blur_iterations;
    std::function<float()> get_blur_offset;
};

/**
 * Scenegraph transformer node attached at TRANSFORMER_BLUR to Liquid Glass surfaces.
 * Uses zero-copy child textures when available and Dual-Kawase + optical refraction
 * in GLES3 subpasses, while transparently bypassing during fullscreen game scanout.
 */
class glass_node_t : public wf::scene::transformer_base_node_t
{
  public:
    glass_node_t(wayfire_view view, glass_runtime_context_t ctx);
    ~glass_node_t() override;

    std::string stringify() const override;
    wf::geometry_t get_bounding_box() override;

    void gen_render_instances(
        std::vector<wf::scene::render_instance_uptr>& instances,
        wf::scene::damage_callback push_damage,
        wf::output_t *shown_on) override;

    /** Logical padding in pixels needed around damaged glass regions. */
    int current_padding() const;

    wayfire_view get_view() const
    {
        return view;
    }

  private:
    friend class glass_render_instance_t;

    wayfire_view view;
    glass_runtime_context_t ctx;
    kawase_blur_t kawase;
};
}
