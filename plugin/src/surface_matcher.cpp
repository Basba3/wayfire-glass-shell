#include "surface_matcher.hpp"

#include <wayfire/core.hpp>

namespace wf::liquid_glass
{
namespace
{
std::string lookup_app_id(uint32_t view_id)
{
    for (auto view : wf::get_core().get_all_views())
    {
        if (view && view->get_id() == view_id)
        {
            return view->get_app_id();
        }
    }
    return {};
}
}
surface_matcher_t::surface_matcher_t()
    : matcher("liquid-glass/enabled_for")
{}

bool surface_matcher_t::should_apply(wayfire_view view)
{
    if (!view || !view->is_mapped())
    {
        return false;
    }

    auto it = overrides.find(view->get_id());
    if (it != overrides.end())
    {
        return it->second.enabled;
    }

    const std::string app_id = view->get_app_id();
    if (app_id == "wallpaper")
    {
        return false;
    }

    return matcher.matches(view);
}

glass_surface_params_t surface_matcher_t::default_params_for_app(const std::string& app_id) const
{
    const wf::color_t tint = opt_tint;
    glass_surface_params_t params{
        .enabled = true,
        .has_custom_region = false,
        .local_region = {0, 0, 0, 0},
        .corner_radius = static_cast<float>((double)opt_corner_radius),
        .refraction_strength = static_cast<float>((double)opt_refraction),
        .ior = static_cast<float>((double)opt_ior),
        .dispersion = static_cast<float>((double)opt_dispersion),
        .bevel_width = static_cast<float>((double)opt_bevel),
        .fresnel_intensity = static_cast<float>((double)opt_fresnel),
        .saturation = static_cast<float>((double)opt_saturation),
        .tint_color = glm::vec4(tint.r, tint.g, tint.b, tint.a),
    };

    if (app_id == "wayfire-glass-menubar")
    {
        params.corner_radius = 16.0f;
        params.bevel_width = 16.0f;
        params.refraction_strength = 28.0f;
        params.fresnel_intensity = 0.48f;
    }
    else if (app_id == "wayfire-glass-dock")
    {
        params.corner_radius = 24.0f;
        params.bevel_width = 22.0f;
        params.refraction_strength = 42.0f;
        params.fresnel_intensity = 0.58f;
    }
    else if (app_id == "wayfire-glass-launcher")
    {
        params.has_custom_region = true;
        params.local_region = {16.0, 16.0, 628.0, 440.0};
        params.corner_radius = 22.0f;
        params.bevel_width = 20.0f;
        params.refraction_strength = 36.0f;
        params.fresnel_intensity = 0.48f;
    }
    else if (app_id == "wayfire-glass-settings")
    {
        params.has_custom_region = true;
        params.local_region = {14.0, 14.0, 852.0, 582.0};
        params.corner_radius = 22.0f;
        params.bevel_width = 20.0f;
        params.refraction_strength = 34.0f;
        params.fresnel_intensity = 0.46f;
    }
    else if (app_id == "wayfire-glass-control")
    {
        params.has_custom_region = true;
        params.local_region = {10.0, 10.0, 362.0, 528.0};
        params.corner_radius = 22.0f;
        params.bevel_width = 20.0f;
        params.refraction_strength = 34.0f;
        params.fresnel_intensity = 0.46f;
    }
    else if (app_id == "wayfire-glass-wallpapers")
    {
        params.has_custom_region = true;
        params.local_region = {14.0, 14.0, 872.0, 542.0};
        params.corner_radius = 22.0f;
        params.bevel_width = 20.0f;
        params.refraction_strength = 34.0f;
        params.fresnel_intensity = 0.46f;
    }
    else if (app_id.rfind("wayfire-glass-widget", 0) == 0)
    {
        params.corner_radius = 20.0f;
        params.bevel_width = 20.0f;
        params.refraction_strength = 40.0f;
        params.fresnel_intensity = 0.56f;
    }

    apply_global_to(params, app_id);
    return params;
}

void surface_matcher_t::apply_global_to(glass_surface_params_t& params, const std::string& app_id) const
{
    if (global_override.has_refraction)
    {
        params.refraction_strength = (app_id == "wayfire-glass-menubar")
            ? global_override.refraction_strength * 0.65f
            : global_override.refraction_strength;
    }
    if (global_override.has_dispersion)
    {
        params.dispersion = global_override.dispersion;
    }
    if (global_override.has_tint_alpha)
    {
        params.tint_color = glm::vec4(0.95f, 0.95f, 0.95f, global_override.tint_alpha);
    }
    const bool fixed_modal_card = app_id == "wayfire-glass-launcher" ||
        app_id == "wayfire-glass-settings" ||
        app_id == "wayfire-glass-control" ||
        app_id == "wayfire-glass-wallpapers";
    if (global_override.has_corner_radius && !fixed_modal_card)
    {
        params.corner_radius = global_override.corner_radius;
    }
}

glass_surface_params_t surface_matcher_t::resolve_params(wayfire_view view)
{
    if (!view)
    {
        return {};
    }

    const std::string app_id = view->get_app_id();
    auto it = overrides.find(view->get_id());
    if (it != overrides.end())
    {
        glass_surface_params_t p = it->second;
        apply_global_to(p, app_id);
        return p;
    }

    return default_params_for_app(app_id);
}

void surface_matcher_t::set_ipc_override(uint32_t view_id, const glass_surface_params_t& params)
{
    overrides[view_id] = params;
}

void surface_matcher_t::set_ipc_region(uint32_t view_id, wf::geometry_t local_region, float corner_radius)
{
    auto it = overrides.find(view_id);
    if (it == overrides.end())
    {
        it = overrides.emplace(view_id, default_params_for_app(lookup_app_id(view_id))).first;
    }

    auto& entry = it->second;
    entry.has_custom_region = true;
    entry.local_region = (local_region.width > 0.0 && local_region.height > 0.0)
        ? local_region
        : wf::geometry_t{0.0, 0.0, 0.0, 0.0};
    if (corner_radius >= 0.0f)
    {
        entry.corner_radius = corner_radius;
    }
}

void surface_matcher_t::set_ipc_enabled(uint32_t view_id, bool enabled)
{
    auto it = overrides.find(view_id);
    if (it == overrides.end())
    {
        it = overrides.emplace(view_id, default_params_for_app(lookup_app_id(view_id))).first;
    }
    it->second.enabled = enabled;
}

void surface_matcher_t::set_global_params(const glass_global_params_t& global)
{
    global_override = global;
}

void surface_matcher_t::clear_override(uint32_t view_id)
{
    overrides.erase(view_id);
}
}
