#pragma once

namespace reflet {

// Opens (or raises) the compact quality panel used from the stream HUD.
// Values are stored in the shared config and apply to the next session: the
// console negotiates resolution/fps/HDR once, at launch.
void show_stream_settings_window();

}  // namespace reflet
