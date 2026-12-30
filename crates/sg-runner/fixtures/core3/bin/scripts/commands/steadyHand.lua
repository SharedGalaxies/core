-- An invented command for tests.
SteadyHandCommand = {
	name = "steadyhand",
	strain = 120, -- of an invented pool
	duration = 20,
	--unused = later()
	clientEffect = "clienteffect/steady_hand.cef",
	mode = SINGLE_MODE,
}

AddCommand(SteadyHandCommand)
