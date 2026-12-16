import { verifyArchivedVoiceHelpers } from '@adea-ai/app-framework/voice-build'

const options = JSON.parse(process.argv[2] ?? '') as Parameters<
  typeof verifyArchivedVoiceHelpers
>[0]
verifyArchivedVoiceHelpers(options)
