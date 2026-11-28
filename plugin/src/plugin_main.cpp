#include <algorithm>
#include <map>
#include <memory>
#include <string>
#include <unordered_map>
#include <vector>

#include <wayfire/core.hpp>
#include <wayfire/option-wrapper.hpp>
#include <wayfire/output-layout.hpp>
#include <wayfire/output.hpp>
#include <wayfire/plugin.hpp>
#include <wayfire/plugins/common/shared-core-data.hpp>
#include <wayfire/plugins/ipc/ipc-helpers.hpp>
#include <wayfire/plugins/ipc/ipc-method-repository.hpp>
#include <wayfire/render-manager.hpp>
#include <wayfire/render.hpp>
#include <wayfire/signal-definitions.hpp>
#include <wayfire/util/log.hpp>
#include <wayfire/view-transform.hpp>

#include "glass_shader.hpp"
#include "glass_transformer.hpp"
#include "surface_matcher.hpp"

namespace
{
constexpr const char *TRANSFORMER_NAME = "liquid-glass";

double json_number_or(const wf::json_t& data, const char *key, double fallback)
{
    if (!data.has_member(key))
    {
        return fallback;
    }
    if (data[key].is_double())
    {
        return data[key].as_double();
    }
    if (data[key].is_int64())
    {
        return static_cast<double>(data[key].as_int64());
    }
    if (data[key].is_int())
    {
        return static_cast<double>(data[key].as_int());
    }
    return fallback;
}

wayfire_view resolve_ipc_view(const wf::json_t& data)
{
    if (auto id = wf::ipc::json_get_optional_view_id(data))
    {
        return wf::ipc::find_view_by_id(static_cast<uint32_t>(*id));
    }

    if (auto app_id = wf::ipc::json_get_optional_string(data, "app-id"))
    {
        for (auto view : wf::get_core().get_all_views())
        {
            if (view && view->is_mapped() && view->get_app_id() == *app_id)
            {
                return view;
            }
        }
    }
    return nullptr;
}
}

class wayfire_liquid_glass : public wf::plugin_interface_t
{
  public:
    void init() override
    {
        if (!wf::get_core().is_gles2())
        {
            LOGE("liquid-glass: Wayfire is not running on the GLES2/3 renderer; plugin disabled.");
            return;
        }

        auto& core = wf::get_core();
        core.connect(&on_view_mapped);
        core.connect(&on_view_unmapped);
        core.connect(&on_view_app_id_changed);
        core.connect(&on_render_pass_begin);
        core.output_layout->connect(&on_output_added);
        core.output_layout->connect(&on_output_removed);

        for (auto wo : core.output_layout->get_outputs())
        {
            track_output(wo);
        }

        for (auto view : core.get_all_views())
        {
            sync_view_transformer(view);
        }

        register_ipc_methods();
        LOGI("liquid-glass: initialized (Wayfire ABI ", WAYFIRE_API_ABI_VERSION, ")");
    }

    void fini() override
    {
        unregister_ipc_methods();

        on_view_mapped.disconnect();
        on_view_unmapped.disconnect();
        on_view_app_id_changed.disconnect();
        on_render_pass_begin.disconnect();
        on_output_added.disconnect();
        on_output_removed.disconnect();

        output_fullscreen_conns.clear();
        fullscreen_outputs.clear();
        for (auto& [wo, hook] : output_damage_hooks)
        {
            if (wo && wo->render && hook)
            {
                wo->render->rem_effect(hook.get());
            }
        }
        output_damage_hooks.clear();

        for (auto& [view_id, entry] : tracked_nodes)
        {
            if (entry.view && entry.view->get_transformed_node())
            {
                entry.view->get_transformed_node()->rem_transformer(TRANSFORMER_NAME);
            }
        }
        tracked_nodes.clear();
        shader.release_resources();
    }

  private:
    struct tracked_node_t
    {
        wayfire_view view;
        std::shared_ptr<wf::liquid_glass::glass_node_t> node;
    };

    wf::shared_data::ref_ptr_t<wf::ipc::method_repository_t> ipc_repo;
    wf::liquid_glass::surface_matcher_t matcher;
    wf::liquid_glass::glass_shader_t shader;

    wf::option_wrapper_t<int> opt_blur_iters{"liquid-glass/blur_iterations"};
    wf::option_wrapper_t<double> opt_blur_offset{"liquid-glass/blur_offset"};
    wf::option_wrapper_t<bool> opt_bypass_fullscreen{"liquid-glass/bypass_on_fullscreen"};

    bool global_enabled = true;
    int runtime_blur_iters = -1;
    double runtime_blur_offset = -1.0;
    int runtime_bypass_fullscreen = -1;
    std::unordered_map<uint32_t, tracked_node_t> tracked_nodes;
    std::map<wf::output_t*, bool> fullscreen_outputs;
    std::map<wf::output_t*, std::unique_ptr<wf::signal::connection_t<wf::fullscreen_layer_focused_signal>>>
        output_fullscreen_conns;
    std::map<wf::output_t*, std::unique_ptr<wf::effect_hook_t>> output_damage_hooks;

    bool effective_bypass_fullscreen() const
    {
        return (runtime_bypass_fullscreen >= 0)
            ? (runtime_bypass_fullscreen != 0)
            : static_cast<bool>(opt_bypass_fullscreen);
    }

    bool is_output_bypassed(wf::output_t *output) const
    {
        if (!global_enabled)
        {
            return true;
        }
        if (!effective_bypass_fullscreen() || !output)
        {
            return false;
        }
        auto it = fullscreen_outputs.find(output);
        return it != fullscreen_outputs.end() && it->second;
    }

    void track_output(wf::output_t *output)
    {
        if (!output || output_fullscreen_conns.count(output))
        {
            return;
        }

        fullscreen_outputs[output] = false;
        auto conn = std::make_unique<wf::signal::connection_t<wf::fullscreen_layer_focused_signal>>(
            [this, output] (wf::fullscreen_layer_focused_signal *ev)
        {
            fullscreen_outputs[output] = ev->has_promoted;
            if (effective_bypass_fullscreen())
            {
                damage_views_on_output(output);
            }
        });
        output->connect(conn.get());
        output_fullscreen_conns[output] = std::move(conn);

        auto dmg_hook = std::make_unique<wf::effect_hook_t>([this, output] ()
        {
            expand_output_glass_damage(output);
        });
        output->render->add_effect(dmg_hook.get(), wf::OUTPUT_EFFECT_DAMAGE);
        output_damage_hooks[output] = std::move(dmg_hook);
    }

    void untrack_output(wf::output_t *output)
    {
        if (auto it = output_damage_hooks.find(output); it != output_damage_hooks.end())
        {
            if (output && output->render && it->second)
            {
                output->render->rem_effect(it->second.get());
            }
            output_damage_hooks.erase(it);
        }
        output_fullscreen_conns.erase(output);
        fullscreen_outputs.erase(output);
    }

    void damage_views_on_output(wf::output_t *output)
    {
        for (auto& [id, entry] : tracked_nodes)
        {
            if (entry.view && entry.view->get_output() == output)
            {
                entry.view->damage();
            }
        }
    }

    void damage_all_tracked_views()
    {
        for (auto& [id, entry] : tracked_nodes)
        {
            if (entry.view)
            {
                entry.view->damage();
            }
        }
    }

    wf::liquid_glass::glass_runtime_context_t make_context()
    {
        return wf::liquid_glass::glass_runtime_context_t{
            .matcher = &matcher,
            .shader = &shader,
            .is_output_bypassed = [this] (wf::output_t *wo) { return is_output_bypassed(wo); },
            .get_blur_iterations = [this] () {
                return (runtime_blur_iters > 0) ? runtime_blur_iters : static_cast<int>(opt_blur_iters);
            },
            .get_blur_offset = [this] () {
                return (runtime_blur_offset > 0.0)
                    ? static_cast<float>(runtime_blur_offset)
                    : static_cast<float>(static_cast<double>(opt_blur_offset));
            },
        };
    }

    void sync_view_transformer(wayfire_view view)
    {
        if (!view)
        {
            return;
        }

        const uint32_t id = view->get_id();
        const bool want = matcher.should_apply(view);
        auto it = tracked_nodes.find(id);

        if (want && it == tracked_nodes.end())
        {
            auto node = std::make_shared<wf::liquid_glass::glass_node_t>(view, make_context());
            view->get_transformed_node()->add_transformer(node, wf::TRANSFORMER_BLUR, TRANSFORMER_NAME);
            tracked_nodes[id] = tracked_node_t{.view = view, .node = std::move(node)};
            view->damage();
        }
        else if (!want && it != tracked_nodes.end())
        {
            if (view->get_transformed_node())
            {
                view->get_transformed_node()->rem_transformer(TRANSFORMER_NAME);
            }
            tracked_nodes.erase(it);
            view->damage();
        }
    }

    void remove_view_transformer(wayfire_view view)
    {
        if (!view)
        {
            return;
        }

        const uint32_t id = view->get_id();
        auto it = tracked_nodes.find(id);
        if (it != tracked_nodes.end())
        {
            if (view->get_transformed_node())
            {
                view->get_transformed_node()->rem_transformer(TRANSFORMER_NAME);
            }
            tracked_nodes.erase(it);
        }
        matcher.clear_override(id);
    }

    void register_ipc_methods()
    {
        ipc_repo->register_method("liquid-glass/status", [this] (wf::json_t) -> wf::json_t
        {
            wf::json_t resp = wf::ipc::json_ok();
            resp["enabled"] = global_enabled;
            resp["tracked_views"] = static_cast<int>(tracked_nodes.size());

            wf::json_t fs_arr = wf::json_t::array();
            for (const auto& [wo, fs] : fullscreen_outputs)
            {
                if (fs && wo)
                {
                    fs_arr.append(wo->to_string());
                }
            }
            resp["fullscreen_outputs"] = fs_arr;
            return resp;
        });

        ipc_repo->register_method("liquid-glass/set-enabled", [this] (wf::json_t data) -> wf::json_t
        {
            const bool enabled = wf::ipc::json_get_bool(data, "enabled");
            if (auto view = resolve_ipc_view(data))
            {
                matcher.set_ipc_enabled(view->get_id(), enabled);
                sync_view_transformer(view);
                return wf::ipc::json_ok();
            }

            global_enabled = enabled;
            damage_all_tracked_views();
            return wf::ipc::json_ok();
        });

        ipc_repo->register_method("liquid-glass/set-region", [this] (wf::json_t data) -> wf::json_t
        {
            auto view = resolve_ipc_view(data);
            if (!view)
            {
                return wf::ipc::json_error("Target view not found (provide id or app-id)");
            }

            const wf::geometry_t region{
                json_number_or(data, "x", 0.0),
                json_number_or(data, "y", 0.0),
                json_number_or(data, "width", 0.0),
                json_number_or(data, "height", 0.0),
            };
            const float radius = static_cast<float>(json_number_or(data, "corner-radius", -1.0));
            matcher.set_ipc_region(view->get_id(), region, radius);
            sync_view_transformer(view);
            view->damage();
            return wf::ipc::json_ok();
        });

        ipc_repo->register_method("liquid-glass/set-global-params", [this] (wf::json_t data) -> wf::json_t
        {
            auto g = matcher.get_global_params();
            if (data.has_member("corner-radius"))
            {
                g.has_corner_radius = true;
                g.corner_radius = static_cast<float>(json_number_or(data, "corner-radius", g.corner_radius));
            }
            if (data.has_member("refraction-strength"))
            {
                g.has_refraction = true;
                g.refraction_strength = static_cast<float>(json_number_or(data, "refraction-strength", g.refraction_strength));
            }
            if (data.has_member("dispersion"))
            {
                g.has_dispersion = true;
                g.dispersion = static_cast<float>(json_number_or(data, "dispersion", g.dispersion));
            }
            if (data.has_member("tint-alpha"))
            {
                g.has_tint_alpha = true;
                g.tint_alpha = static_cast<float>(json_number_or(data, "tint-alpha", g.tint_alpha));
            }
            matcher.set_global_params(g);

            if (data.has_member("blur-iterations"))
            {
                runtime_blur_iters = std::clamp(static_cast<int>(json_number_or(data, "blur-iterations", 3.0)), 1, 6);
            }
            if (data.has_member("blur-offset"))
            {
                runtime_blur_offset = std::clamp(json_number_or(data, "blur-offset", 2.0), 0.25, 10.0);
            }
            if (data.has_member("bypass-on-fullscreen"))
            {
                runtime_bypass_fullscreen = wf::ipc::json_get_bool(data, "bypass-on-fullscreen") ? 1 : 0;
            }

            damage_all_tracked_views();
            return wf::ipc::json_ok();
        });
    }

    void unregister_ipc_methods()
    {
        ipc_repo->unregister_method("liquid-glass/status");
        ipc_repo->unregister_method("liquid-glass/set-enabled");
        ipc_repo->unregister_method("liquid-glass/set-region");
        ipc_repo->unregister_method("liquid-glass/set-global-params");
    }

    wf::signal::connection_t<wf::view_mapped_signal> on_view_mapped =
        [this] (wf::view_mapped_signal *ev)
    {
        sync_view_transformer(ev->view);
    };

    wf::signal::connection_t<wf::view_unmapped_signal> on_view_unmapped =
        [this] (wf::view_unmapped_signal *ev)
    {
        remove_view_transformer(ev->view);
    };

    wf::signal::connection_t<wf::view_app_id_changed_signal> on_view_app_id_changed =
        [this] (wf::view_app_id_changed_signal *ev)
    {
        sync_view_transformer(ev->view);
    };

    wf::signal::connection_t<wf::output_added_signal> on_output_added =
        [this] (wf::output_added_signal *ev)
    {
        track_output(ev->output);
    };

    wf::signal::connection_t<wf::output_pre_remove_signal> on_output_removed =
        [this] (wf::output_pre_remove_signal *ev)
    {
        untrack_output(ev->output);
    };

    void expand_output_glass_damage(wf::output_t *output)
    {
        if (!global_enabled || tracked_nodes.empty() || !output || !output->render || is_output_bypassed(output))
        {
            return;
        }

        wf::regionf_t cur = output->render->get_scheduled_damage();
        if (cur.empty())
        {
            return;
        }

        // Expand any partial damage touching a glass surface to that surface's full bounding box.
        // Without this, Dual-Kawase blur samples across the damage boundary between freshly repainted
        // background pixels and previous-frame glass pixels already sitting in the swapchain buffer.
        const wf::geometry_t out_geo = output->get_relative_geometry();
        wf::regionf_t accumulated = cur;
        wf::regionf_t extra;
        bool grew = true;
        for (size_t pass = 0; grew && pass < tracked_nodes.size(); ++pass)
        {
            grew = false;
            for (const auto& [id, entry] : tracked_nodes)
            {
                if (!entry.view || !entry.view->is_mapped() || entry.view->get_output() != output)
                {
                    continue;
                }
                const wf::geometry_t bbox = entry.node->get_bounding_box();
                if (bbox.width <= 0.0 || bbox.height <= 0.0)
                {
                    continue;
                }

                const wf::regionf_t clamped_box = wf::regionf_t{bbox} & out_geo;
                if (clamped_box.empty() || (accumulated & clamped_box).empty())
                {
                    continue;
                }

                // Only add the un-damaged remainder of the glass surface bbox.
                const wf::regionf_t missing = clamped_box ^ (accumulated & clamped_box);
                if (!missing.empty())
                {
                    accumulated |= missing;
                    extra |= missing;
                    grew = true;
                }
            }
        }

        if (!extra.empty())
        {
            output->render->damage(extra, false);
        }
    }

    wf::signal::connection_t<wf::render_pass_begin_signal> on_render_pass_begin =
        [this] (wf::render_pass_begin_signal *)
    {
        // Handled cleanly in OUTPUT_EFFECT_DAMAGE prior to render-pass / swapchain attachment.
    };
};

DECLARE_WAYFIRE_PLUGIN(wayfire_liquid_glass);
