// JavaScript for Automation. Arguments come from the player and control enums.
function run([bundle, command]) {
    const app = Application(bundle)
    if (command === 'status' && !app.running()) return ''
    switch (command) {
        case 'previous': app.previousTrack(); break
        case 'toggle': app.playpause(); break
        case 'next': app.nextTrack(); break
        case 'status': break
        default: app.playerPosition = Number(command)
    }
    const state = app.playerState()
    const result = { playing: state === 'playing' }
    if (state !== 'stopped') {
        // Streams may lack a title, artist or finite duration.
        try {
            const track = app.currentTrack
            result.title = track.name()
            result.artist = track.artist()
            result.duration = track.duration() / (bundle === 'com.spotify.client' ? 1000 : 1)
            result.position = app.playerPosition()
        } catch (_) {}
    }
    return JSON.stringify(result)
}
