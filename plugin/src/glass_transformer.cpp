#include "glass_transformer.hpp"

#include <algorithm>
#include <wayfire/opengl.hpp>

namespace
{
bool is_region_empty(const wf::liquid_glass::glass_surface_params_t& params)
{
    return params.has_custom_region &&
        (params.local_region.width <= 0.0 || params.local_region.height <= 0.0);
}
}

namespace wf::liquid_glass
{
class glass_render_instance_t : public wf::scene::transformer_render_instance_t<glass_node_t>
{
  public:
    glass_render_instance_t(glass_node_t *self,
        wf::scene::damage_callback push_damage,
        wf::output_t *shown_on)
        : transformer_render_instance_t(self, push_damage, shown_on)
    {}

    bool is_bypassed(const glass_surface_params_t& params, wf::output_t *output) const
    {
        return !params.enabled || is_region_empty(params) ||
            (self->ctx.is_output_bypassed && self->ctx.is_output_bypassed(output));
    }

    void schedule_instructions(
        std::vector<wf::scene::render_instruction_t>& instructions,
        const wf::render_target_t& target,
        wf::regionf_t& damage) override
    {
        if (damage.empty() || !has_instances())
        {
            return;
        }

        const auto params = self->ctx.matcher->resolve_params(self->view);
        if (is_bypassed(params, _shown_on))
        {
            for (auto& ch : this->children)
            {
                ch->schedule_instructions(instructions, target, damage);
            }
            return;
        }

        wf::regionf_t our_damage = damage & self->get_bounding_box();
        if (!our_damage.empty())
        {
            instructions.push_back(wf::scene::render_instruction_t{
                .instance = this,
                .target = target,
                .damage = std::move(our_damage),
            });
        }
    }

    wf::scene::direct_scanout try_scanout(wf::output_t *output) override
    {
        const auto params = self->ctx.matcher->resolve_params(self->view);
        if (is_bypassed(params, output))
        {
            return wf::scene::try_scanout_from_list(this->children, output);
        }

        // Glass layers are non-fullscreen overlays; if not covering output, allow scanout below.
        const wf::geometry_t bbox = self->get_bounding_box();
        if (output)
        {
            const wf::geometry_t out_geo = output->get_relative_geometry();
            if (bbox.width < out_geo.width || bbox.height < out_geo.height)
            {
                return wf::scene::direct_scanout::SKIP;
            }
        }
        return wf::scene::direct_scanout::OCCLUSION;
    }

    void render(const wf::scene::render_instruction_t& data) override
    {
        if (data.damage.empty())
        {
            return;
        }

        const wf::geometry_t view_bbox = self->get_children_bounding_box();
        if (view_bbox.width <= 0.0 || view_bbox.height <= 0.0)
        {
            return;
        }

        auto tex = this->get_texture(data.target.scale);
        if (!tex)
        {
            return;
        }

        const auto params = self->ctx.matcher->resolve_params(self->view);
        if (is_bypassed(params, _shown_on))
        {
            data.pass->add_texture(tex, data.target, view_bbox, data.damage);
            return;
        }

        const int blur_iters = self->ctx.get_blur_iterations ? self->ctx.get_blur_iterations() : 3;
        const float blur_offset = self->ctx.get_blur_offset ? self->ctx.get_blur_offset() : 2.0f;
        const int padding = kawase_blur_t::calculate_padding(blur_iters, blur_offset);

        const wf::geometry_t padded_bbox{
            view_bbox.x - static_cast<double>(padding),
            view_bbox.y - static_cast<double>(padding),
            view_bbox.width + 2.0 * static_cast<double>(padding),
            view_bbox.height + 2.0 * static_cast<double>(padding),
        };

        const wf::gles_texture_t fg_tex(tex);
        bool glass_drawn = false;

        data.pass->custom_gles_subpass([&]
        {
            if (self->kawase.prepare(data.target, padded_bbox, blur_iters, blur_offset))
            {
                self->ctx.shader->render(
                    data.target,
                    view_bbox,
                    data.damage,
                    fg_tex,
                    self->kawase.get_texture_id(),
                    self->kawase.get_copied_fb_box(),
                    params);
                glass_drawn = true;
            }
        });

        if (!glass_drawn)
        {
            data.pass->add_texture(tex, data.target, view_bbox, data.damage);
        }
    }
};

glass_node_t::glass_node_t(wayfire_view view, glass_runtime_context_t ctx)
    : transformer_base_node_t(false), view(view), ctx(std::move(ctx))
{}

glass_node_t::~glass_node_t()
{
    kawase.release_resources();
    release_buffers();
}

std::string glass_node_t::stringify() const
{
    return "liquid-glass";
}

wf::geometry_t glass_node_t::get_bounding_box()
{
    return get_children_bounding_box();
}

int glass_node_t::current_padding() const
{
    const int blur_iters = ctx.get_blur_iterations ? ctx.get_blur_iterations() : 3;
    const float blur_offset = ctx.get_blur_offset ? ctx.get_blur_offset() : 2.0f;
    return kawase_blur_t::calculate_padding(blur_iters, blur_offset);
}

void glass_node_t::gen_render_instances(
    std::vector<wf::scene::render_instance_uptr>& instances,
    wf::scene::damage_callback push_damage,
    wf::output_t *shown_on)
{
    auto inst = std::make_unique<glass_render_instance_t>(this, push_damage, shown_on);
    if (inst->has_instances())
    {
        instances.push_back(std::move(inst));
    }
}
}
