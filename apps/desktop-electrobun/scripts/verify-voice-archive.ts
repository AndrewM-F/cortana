import { runPackagedVoiceGate, type PackagedVoiceOptions } from './packaged-voice'

runPackagedVoiceGate(JSON.parse(process.argv[2] ?? '') as PackagedVoiceOptions)
