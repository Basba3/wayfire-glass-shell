#pragma once

#include <cstdint>
#include <string>
#include <unordered_map>

#include <glm/vec4.hpp>

#include <wayfire/config/types.hpp>
#include <wayfire/geometry.hpp>
#include <wayfire/matcher.hpp>
#include <wayfire/option-wrapper.hpp>
#include <wayfire/view.hpp>

namespace wf::liquid_glass
{
/**
 * Optical and geometric parameters for a single Liquid Glass surface.
 */
struct glass_surface_params_t
{
    bool enabled = true;
    bool has_custom_region = false;
    wf::geometry_t local_region{0, 0, 0, 0};

    float corner_radius = 18.0f;
    float refraction_strength = 22.0f;
    float ior = 1.48f;
    float dispersion = 0.18f;
    float bevel_width = 16.0f;
    float fresnel_intensity = 0.38f;
    float saturation = 1.25f;
    glm::vec4 tint_color{0.12f, 0.14f, 0.19f, 0.22f};
};

struct glass_global_params_t
{
    bool has_corner_radius = false;
    float corner_radius = 18.0f;
    bool has_refraction = false;
    float refraction_strength = 34.0f;
    bool has_dispersion = false;
    float dispersion = 0.20f;
    bool has_tint_alpha = false;
    float tint_alpha = 0.10f;
};

/**
 * Matches Wayfire views (including wlr-layer-shell surfaces via namespace/app_id)
 * and resolves per-surface Liquid Glass parameters with optional IPC overrides.
 */
class surface_matcher_t
{
  public:
    surface_matcher_t();

    bool should_apply(wayfire_view view);
    glass_surface_params_t resolve_params(wayfire_view view);

    void set_ipc_override(uint32_t view_id, const glass_surface_params_t& params);
    void set_ipc_region(uint32_t view_id, wf::geometry_t local_region, float corner_radius);
    void set_ipc_enabled(uint32_t view_id, bool enabled);
    void set_global_params(const glass_global_params_t& global);
    const glass_global_params_t& get_global_params() const { return global_override; }
    void clear_override(uint32_t view_id);

  private:
    wf::view_matcher_t matcher;
    wf::option_wrapper_t<double> opt_corner_radius{"liquid-glass/corner_radius"};
    wf::option_wrapper_t<double> opt_refraction{"liquid-glass/refraction_strength"};
    wf::option_wrapper_t<double> opt_ior{"liquid-glass/ior"};
    wf::option_wrapper_t<double> opt_dispersion{"liquid-glass/dispersion"};
    wf::option_wrapper_t<double> opt_bevel{"liquid-glass/bevel_width"};
    wf::option_wrapper_t<double> opt_fresnel{"liquid-glass/fresnel_intensity"};
    wf::option_wrapper_t<double> opt_saturation{"liquid-glass/saturation"};
    wf::option_wrapper_t<wf::color_t> opt_tint{"liquid-glass/tint_color"};

    glass_global_params_t global_override;
    std::unordered_map<uint32_t, glass_surface_params_t> overrides;

    glass_surface_params_t default_params_for_app(const std::string& app_id) const;
    void apply_global_to(glass_surface_params_t& params, const std::string& app_id) const;
};
}
