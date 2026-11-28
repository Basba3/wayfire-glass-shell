project(
  'wayfire-liquid-glass',
  'cpp',
  version: '0.1.0',
  license: 'MIT',
  meson_version: '>=0.59.0',
  default_options: [
    'cpp_std=c++20',
    'warning_level=2',
    'optimization=2',
  ],
)

wayfire = dependency('wayfire', version: '>=0.11.0')
wfconfig = dependency('wf-config', version: '>=0.11.0')
wlroots = dependency('wlroots-0.20')
glm = dependency('glm')
glesv2 = dependency('glesv2')
pixman = dependency('pixman-1')

plugin_deps = [wayfire, wfconfig, wlroots, glm, glesv2, pixman]

shared_module(
  'liquid-glass',
  [
    'src/plugin_main.cpp',
    'src/surface_matcher.cpp',
    'src/kawase_blur.cpp',
    'src/glass_shader.cpp',
    'src/glass_transformer.cpp',
  ],
  dependencies: plugin_deps,
  cpp_args: ['-DWLR_USE_UNSTABLE'],
  install: true,
  install_dir: wayfire.get_variable(pkgconfig: 'plugindir'),
)

install_data(
  'metadata/liquid-glass.xml',
  install_dir: wayfire.get_variable(pkgconfig: 'metadatadir'),
)
