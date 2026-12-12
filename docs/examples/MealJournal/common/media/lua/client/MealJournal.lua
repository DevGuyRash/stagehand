MealJournal = {}

function MealJournal.reset()
    MealJournal.meals = 0
    MealJournal.previous = nil
end

MealJournal.reset()
Events.OnPlayerUpdate.Add(function(p)
    if p ~= getSpecificPlayer(0) then return end
    local hunger = p:getStats():get(CharacterStat.HUNGER)
    if MealJournal.previous and MealJournal.previous - hunger > 0.01 then
        MealJournal.meals = MealJournal.meals + 1
    end
    MealJournal.previous = hunger
end)
